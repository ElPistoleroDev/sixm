//! `car.out_when_removed`: our player is put out of a car when the server
//! removes it.
//!
//! A car the server removes while we sit in it stays here until we get out
//! (`puppets::retire_car`), as it may be gone for reasons that are no business
//! of ours: a reload, a hand-over, a lost owner. A script that is about to
//! have the server remove the car (parking it, say) asks here first. Then we
//! leave it the way an admin's move makes us leave one, and stand where our
//! seat was. The car filled that place, so it is clear of walls, and the car
//! itself is hidden in the frame after we are out, before we are set down.
//!
//! Nothing goes on the wire, and no car is removed here: without the server's
//! removal an ask is forgotten after [`ASKED_FOR`].

use super::*;
use crate::puppets;
use larp_net::ObjectKind;

/// How long an ask waits for the server to remove the car.
const ASKED_FOR: Duration = Duration::from_secs(10);
/// How long we try, in the air or dead included. After it the car stays until
/// the player gets out, as without an ask.
const TRY_FOR: Duration = Duration::from_secs(10);
/// A car whose middle is this high above the ground (m) at most stands on it.
const STANDS: f32 = 3.0;
/// A seat read farther than this (m) from its car is not believed.
const SEAT_NEAR: f32 = 12.0;
/// We stand at least this long before a firm floor ends the watch.
const STOOD: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    /// Waiting for the server to remove the car.
    Asked { until: Instant },
    /// It is removed and we are still in it. `spot` is where we will stand,
    /// known once the game was asked to take us out.
    Leaving {
        since: Instant,
        spot: Option<Vector3>,
    },
    /// Set down at `spot`: the ground has to carry us.
    Landing { since: Instant, spot: Vector3 },
}

struct Out {
    owner: String,
    player: u32,
    me: Guid,
    car: Guid,
    id: u32,
    stage: Stage,
}

static OUT: Mutex<Option<Out>> = Mutex::new(None);

fn out() -> std::sync::MutexGuard<'static, Option<Out>> {
    OUT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks to be put out of the shared car `id` when the server removes it.
/// `Err` says why not; the car then stays until the player gets out.
pub(crate) fn ask(m: &Mod, view: Option<&View>, owner: &str, id: u32) -> Result<(), &'static str> {
    const NOT_IN: &str = "You are not in that car.";
    let view = view.ok_or("Not connected to a server.")?;
    let player = view.id.ok_or("Not connected to a server.")?;
    if !crate::story::free(m) {
        return Err("Not in free roam.");
    }
    if crate::race::current_lock().is_some() {
        return Err("A race is on.");
    }
    if pending() {
        return Err("A teleport is under way.");
    }
    let me = game::player_ped(m).ok_or(NOT_IN)?;
    if crate::combat::dead() || !alive(m, me) {
        return Err("You are dead.");
    }
    let car = world::vehicle_of(m, me).ok_or(NOT_IN)?;
    let shared = view
        .objects
        .get(&id)
        .is_some_and(|o| o.kind == ObjectKind::Vehicle && o.street.is_none());
    if !shared
        || objects::object_id_for_vehicle(car) != Some(id)
        || world::seat_of(m, me, car).is_none()
    {
        return Err(NOT_IN);
    }
    // There may be no floor beside a boat, and an aircraft may be anywhere.
    // An unread answer counts as one.
    let model = world::model_of(m, car).filter(|model| *model != 0);
    let road = model.is_some_and(|model| {
        [
            n::IS_THIS_MODEL_A_HELI,
            n::IS_THIS_MODEL_A_PLANE,
            n::IS_THIS_MODEL_A_BOAT,
        ]
        .iter()
        .all(|&q| m.call(q, &Args::new().u64(model)).is_some_and(|r| !r.bool()))
    });
    if !road {
        return Err("Not from a boat or an aircraft.");
    }
    let mut out = out();
    if out
        .as_ref()
        .is_some_and(|o| !matches!(o.stage, Stage::Asked { .. }))
    {
        return Err("Already getting out.");
    }
    *out = Some(Out {
        owner: owner.to_owned(),
        player,
        me,
        car,
        id,
        stage: Stage::Asked {
            until: Instant::now() + ASKED_FOR,
        },
    });
    Ok(())
}

/// Resource `owner` stops: what it asked for is dropped. One under way goes
/// on, as its car is gone already.
pub(crate) fn release(owner: &str) {
    let mut out = out();
    if out
        .as_ref()
        .is_some_and(|o| o.owner == owner && matches!(o.stage, Stage::Asked { .. }))
    {
        *out = None;
    }
}

/// After the net tick, which takes removed cars away, and not under its lock.
pub(crate) fn tick(m: &Mod) {
    // Not held meanwhile: the view is behind the connection's lock, which a
    // script's `ask` already has.
    let taken = out().take();
    let Some(now) = taken else { return };
    let kept = step(m, now, Instant::now());
    *out() = kept;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Next {
    Wait,
    Drop,
    Leave,
}

/// What an ask does: `inside` is whether we are in any car, `ours` whether it
/// is the one asked for, `removed` whether the server took that one away.
fn asked(inside: Option<bool>, ours: bool, removed: bool, late: bool) -> Next {
    match inside {
        Some(false) => Next::Drop,
        Some(true) if !ours => Next::Drop,
        Some(true) if removed => Next::Leave,
        _ if late => Next::Drop,
        _ => Next::Wait,
    }
}

/// How high the car's middle is above the ground it stands on; `None` in the
/// air or with no ground read. `waited`: see [`release`](super::release).
fn stands(z: f32, height: Option<f32>, waited: bool) -> Option<f32> {
    height.filter(|h| *h <= STANDS && (waited || real_height(z, *h)))
}

/// Where we stand: below our seat, on the ground the car stands on. The seat
/// keeps two riders apart.
fn spot(seat: Option<Vector3>, car: Vector3, height: f32) -> Vector3 {
    let from = seat.filter(|s| s.distance(car) <= SEAT_NEAR).unwrap_or(car);
    Vector3::new(from.x, from.y, car.z - height + 1.)
}

/// Our player is seen again once out: hiding the removed car must not take
/// them with it. Logged when they were hidden, so a report says so.
pub(crate) fn shown(m: &Mod, me: Guid) {
    let hidden = m
        .call(n::IS_ENTITY_VISIBLE, &Args::new().guid(me))
        .is_some_and(|r| !r.bool());
    if hidden {
        m.call(n::SET_ENTITY_VISIBLE, &Args::new().guid(me).bool(true).bool(false));
        m.log("car out: our character was hidden after leaving the car; shown again");
    }
}

fn step(m: &Mod, mut o: Out, now: Instant) -> Option<Out> {
    if game::player_ped(m) != Some(o.me) {
        return None;
    }
    let inside = game::in_any_vehicle(m, o.me);
    if let Stage::Asked { until } = o.stage {
        let ours = world::vehicle_of(m, o.me) == Some(o.car);
        // Off the server nothing says it removed the car.
        let removed = puppets::retired(o.car)
            && net::view()
                .is_some_and(|v| v.id == Some(o.player) && !v.objects.contains_key(&o.id));
        match asked(inside, ours, removed, now >= until) {
            Next::Wait => return Some(o),
            Next::Drop => {
                if inside == Some(true) && ours {
                    m.log(&format!("car out: car {} was not removed by the server within 10 s; the ask is dropped", o.id));
                }
                return None;
            }
            Next::Leave => {
                o.stage = Stage::Leaving {
                    since: now,
                    spot: None,
                }
            }
        }
    }
    match o.stage {
        Stage::Asked { .. } => None,
        Stage::Leaving { since, spot } => leave(m, o, inside, since, spot, now),
        Stage::Landing { since, spot } => {
            let age = now.saturating_duration_since(since);
            if inside != Some(false) || age >= CARRIED {
                shown(m, o.me);
                return None;
            }
            let at = game::coords(m, o.me)?;
            match footing(spot, at, altitude(m, o.me)) {
                Footing::Firm if age >= STOOD => {
                    shown(m, o.me);
                    return None;
                }
                Footing::Falling => {
                    m.log("car out: the ground did not carry us; set down again");
                    let _ = place(m, o.me, spot);
                }
                _ => {}
            }
            Some(o)
        }
    }
}

fn leave(
    m: &Mod,
    mut o: Out,
    inside: Option<bool>,
    since: Instant,
    to: Option<Vector3>,
    now: Instant,
) -> Option<Out> {
    let age = now.saturating_duration_since(since);
    if inside == Some(false) {
        // Out without our doing: they stand where the game put them.
        let to = to?;
        let placed = place(m, o.me, to);
        shown(m, o.me);
        m.log(&format!(
            "car out: out of car {} after {} ms, set down {placed}",
            o.id,
            age.as_millis()
        ));
        o.stage = Stage::Landing {
            since: now,
            spot: to,
        };
        return Some(o);
    }
    if age >= TRY_FOR || crate::race::current_lock().is_some() {
        m.log(&format!("car out: still in car {}; it stays until we get out", o.id));
        return None;
    }
    if inside.is_none() || crate::combat::dead() || !alive(m, o.me) || pending() {
        return Some(o);
    }
    if world::vehicle_of(m, o.me) != Some(o.car) {
        return None;
    }
    // A car in the air comes down first.
    let Some(at) = game::coords(m, o.car) else {
        return Some(o);
    };
    let Some(height) = stands(at.z, altitude(m, o.car), age >= GROUND_LOADS) else {
        return Some(o);
    };
    let seat = game::coords(m, o.me);
    // It is nobody's any more, and a moving one would take us along.
    world::set_velocity(m, o.car, Vector3::default());
    crate::ride::clear_pending();
    let asked = world::stop(m, o.me).is_some();
    o.stage = Stage::Leaving {
        since,
        spot: if asked { Some(spot(seat, at, height)) } else { to },
    };
    Some(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_servers_removal_of_the_car_we_sit_in_puts_us_out() {
        assert_eq!(asked(Some(true), true, true, false), Next::Leave);
        // Still the server's: wait, then forget it.
        assert_eq!(asked(Some(true), true, false, false), Next::Wait);
        assert_eq!(asked(Some(true), true, false, true), Next::Drop);
        // Out already, or in another car by now.
        assert_eq!(asked(Some(false), false, true, false), Next::Drop);
        assert_eq!(asked(Some(true), false, true, false), Next::Drop);
        // An unread seat says nothing, but does not wait for ever.
        assert_eq!(asked(None, false, true, false), Next::Wait);
        assert_eq!(asked(None, false, true, true), Next::Drop);
    }

    #[test]
    fn a_car_in_the_air_or_over_unread_ground_waits() {
        assert_eq!(stands(40., Some(0.6), false), Some(0.6));
        assert_eq!(stands(40., Some(2.4), false), Some(2.4), "a lorry");
        assert_eq!(stands(40., Some(9.), true), None, "in the air");
        assert_eq!(stands(40., None, true), None);
        // Our own height is what the game answers with no ground loaded.
        assert_eq!(stands(1.2, Some(1.2), false), None);
        assert_eq!(stands(1.2, Some(1.2), true), Some(1.2));
    }

    #[test]
    fn we_stand_below_our_seat_on_the_cars_ground() {
        let car = Vector3::new(100., 50., 20.7);
        let left = spot(Some(Vector3::new(99.6, 50.2, 21.)), car, 0.7);
        let right = spot(Some(Vector3::new(100.4, 50.2, 21.)), car, 0.7);
        assert_eq!((left.x, left.y), (99.6, 50.2));
        assert!((left.z - 21.).abs() < 0.01, "a metre above the ground at 20");
        assert!(left.distance(right) > 0.5, "two riders do not share a spot");
        // A seat read somewhere else, or not at all: the car's own place.
        for seat in [None, Some(Vector3::new(0., 0., 0.))] {
            let at = spot(seat, car, 0.7);
            assert_eq!((at.x, at.y), (100., 50.));
        }
    }

    #[test]
    fn a_stopped_resource_takes_back_its_ask_but_not_one_under_way() {
        let g = Guid { low: 1, high: 1 };
        let now = Instant::now();
        let with = |stage| Out {
            owner: "park".into(),
            player: 1,
            me: g,
            car: g,
            id: 7,
            stage,
        };
        *out() = Some(with(Stage::Asked { until: now }));
        release("other");
        assert!(out().is_some());
        release("park");
        assert!(out().is_none());
        *out() = Some(with(Stage::Leaving {
            since: now,
            spot: None,
        }));
        release("park");
        assert!(out().is_some());
        *out() = None;
    }
}
