//! `fly.start(opts)`: free flight for the player's own character, as a
//! server's building or staff tools need, until the resource calls
//! `fly.stop()` or stops.
//!
//! The character is held still in the air with no collision (set again every
//! frame, so a teleport or the game putting it back doesn't end it), and the
//! keys move it each frame along where the game's camera looks: W and S
//! forward and back, A and D to the sides, the `up` and `down` keys straight
//! up and down; Shift held is faster, Ctrl slower. The mouse turns the game's
//! own camera as it always does, so the world is still built around the
//! character, and its place is what the server and other players get.
//!
//! The keys do nothing while the console, the menu, a page or a resource
//! holds the input, while `fly.hold(true)` is in force, during a teleport
//! (which has the character then; flight goes on from where it ends), in a
//! car or while dead. Stopping lets the character go where it is, facing the
//! way the camera looks: from high up it falls. Hiding the character is not
//! part of this: a resource that wants that uses `player_alpha`.
//!
//! `opts.invincible` also keeps the character from harm while flying, by
//! god mode's own rules ([`crate::god::God::separate`]): only protection
//! set here is undone when the flight ends, and other players' hits are
//! not applied meanwhile.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use larp_mod_api::{Args, Guid, Mod, Vector3, game, natives as n, vk};

use crate::god::God;
use crate::world;

/// Metres a second forward at the default speed.
pub const DEFAULT_SPEED: f32 = 15.0;
/// The speeds a resource may ask for, m/s.
pub const MIN_SPEED: f32 = 0.1;
pub const MAX_SPEED: f32 = 200.0;
/// Shift held: this many times the speed; Ctrl held: this share of it.
const FAST: f32 = 4.0;
const SLOW: f32 = 0.6;
/// Sideways and up or down go at this share of the forward speed.
const SIDE: f32 = 0.5;
/// The longest frame counted (s): a stall doesn't throw the character far.
const LONGEST_FRAME: f32 = 0.1;

/// What a resource asked for: the forward speed (m/s), the virtual keys
/// that go straight up and down, and whether the character can't be hurt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opts {
    pub speed: f32,
    pub up: u32,
    pub down: u32,
    pub invincible: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self { speed: DEFAULT_SPEED, up: vk::key('e'), down: vk::key('q'), invincible: false }
    }
}

/// The speed a resource gave, checked.
pub fn speed(v: Option<f64>) -> Result<f32, String> {
    match v {
        None => Ok(DEFAULT_SPEED),
        Some(v) if v.is_finite() && (f64::from(MIN_SPEED)..=f64::from(MAX_SPEED)).contains(&v) => Ok(v as f32),
        Some(_) => Err(format!("fly.start: speed {MIN_SPEED} to {MAX_SPEED}")),
    }
}

struct Fly {
    owner: String,
    opts: Opts,
    /// The keys move nothing while held.
    hold: bool,
    /// The character held, once a tick has it.
    ped: Option<Guid>,
    /// The last frame, for how far to go.
    last: Option<Instant>,
}

static FLY: Mutex<Option<Fly>> = Mutex::new(None);
/// A character whose flight ended outside a tick: let go at the next one.
static ENDED: Mutex<Option<Guid>> = Mutex::new(None);

fn fly() -> MutexGuard<'static, Option<Fly>> {
    FLY.lock().unwrap_or_else(PoisonError::into_inner)
}

fn ended() -> MutexGuard<'static, Option<Guid>> {
    ENDED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the flying character from harm when asked; ticked on after the
/// flight until what it set is undone.
static SHIELD: Mutex<Option<God>> = Mutex::new(None);
/// Whether it does now.
static SHIELDED: AtomicBool = AtomicBool::new(false);

/// Whether a flight keeps the character from harm now: relayed hits are
/// not applied.
pub fn invincible() -> bool {
    SHIELDED.load(Ordering::Acquire)
}

fn shield(m: &Mod, want: bool) {
    let mut guard = SHIELD.lock().unwrap_or_else(PoisonError::into_inner);
    let god = guard.get_or_insert_with(God::separate);
    god.want(want);
    god.tick(m);
    SHIELDED.store(god.is_on(), Ordering::Release);
}

/// Whether the player flies now.
pub fn active() -> bool {
    fly().is_some()
}

/// `owner` starts flight, or changes the options of the flight on now.
/// Another resource's flight is taken over.
pub fn start(owner: &str, opts: Opts) {
    let mut f = fly();
    match f.as_mut() {
        Some(f) => {
            f.owner = owner.to_owned();
            f.opts = opts;
        }
        None => *f = Some(Fly { owner: owner.to_owned(), opts, hold: false, ped: None, last: None }),
    }
}

/// The keys stop moving the character (true) or move it again. False when
/// `owner` has no flight on.
pub fn hold(owner: &str, on: bool) -> bool {
    match fly().as_mut() {
        Some(f) if f.owner == owner => {
            f.hold = on;
            true
        }
        _ => false,
    }
}

/// `owner`'s flight ends (it asked, it stopped, or its start failed): the
/// character is let go at the next tick. False when it had none.
pub fn release(owner: &str) -> bool {
    let mut f = fly();
    if !f.as_ref().is_some_and(|f| f.owner == owner) {
        return false;
    }
    if let Some(ped) = f.take().and_then(|f| f.ped) {
        *ended() = Some(ped);
    }
    true
}

/// Lets the character go at once and ends any flight; for sixm unloading.
pub fn stop(m: &Mod) {
    let ped = fly().take().and_then(|f| f.ped);
    let left = ended().take();
    for ped in [ped, left].into_iter().flatten() {
        let_go(m, ped);
    }
    if let Some(god) = SHIELD.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        god.clear(m);
    }
    SHIELDED.store(false, Ordering::Release);
}

/// Which way the keys held push: forward, right and up, each -1 to 1, and
/// whether faster or slower.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Push {
    pub forward: f32,
    pub right: f32,
    pub up: f32,
    pub fast: bool,
    pub slow: bool,
}

impl Push {
    fn none(&self) -> bool {
        self.forward == 0.0 && self.right == 0.0 && self.up == 0.0
    }
}

/// How far to go in a frame of `dt` seconds (capped at [`LONGEST_FRAME`]),
/// with the camera at `pitch` and `heading` (radians, up and
/// counter-clockwise from north positive; facing `(-sin h, cos h)`).
/// Forward follows the camera up and down too; sideways and up stay level.
pub(crate) fn step(push: Push, pitch: f32, heading: f32, speed: f32, dt: f32) -> [f32; 3] {
    let scale = if push.fast {
        FAST
    } else if push.slow {
        SLOW
    } else {
        1.0
    };
    let along = speed * scale * dt.clamp(0.0, LONGEST_FRAME);
    let across = along * SIDE;
    let (look, flat) = (pitch.sin(), pitch.cos());
    let ahead = [-heading.sin() * flat, heading.cos() * flat, look];
    let right = [heading.cos(), heading.sin()];
    [
        ahead[0] * along * push.forward + right[0] * across * push.right,
        ahead[1] * along * push.forward + right[1] * across * push.right,
        ahead[2] * along * push.forward + across * push.up,
    ]
}

/// The keys held now.
fn push(m: &Mod, opts: &Opts) -> Push {
    let down = |k: u32| crate::keys::down(m, k);
    let axis = |plus: u32, minus: u32| f32::from(i8::from(down(plus)) - i8::from(down(minus)));
    Push {
        forward: axis(vk::key('w'), vk::key('s')),
        right: axis(vk::key('d'), vk::key('a')),
        up: axis(opts.up, opts.down),
        fast: down(vk::SHIFT),
        slow: down(vk::CTRL),
    }
}

/// Whether the keys are someone else's now.
fn keys_taken() -> bool {
    crate::resources::holding_input()
        || crate::resources::resource_typing()
        || crate::console::is_open()
        || crate::menu::is_open()
        || crate::nui::captures_game_input()
}

/// Held in the air, through everything.
fn hold_still(m: &Mod, ped: Guid) {
    let _ = m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(ped).bool(true));
    let _ = m.call(n::SET_ENTITY_COLLISION, &Args::new().guid(ped).bool(false).bool(false));
}

/// Back to normal, facing the way the camera looks. A teleport under way
/// keeps its hold: it lets go itself.
fn let_go(m: &Mod, ped: Guid) {
    let _ = m.call(n::SET_ENTITY_COLLISION, &Args::new().guid(ped).bool(true).bool(true));
    if crate::tp::busy() {
        return;
    }
    let _ = m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(ped).bool(false));
    if let Some(view) = crate::sky_cam::view(m) {
        let _ = world::set_heading(m, ped, view.heading.to_degrees().rem_euclid(360.0));
    }
}

pub fn tick(m: &Mod) {
    if let Some(ped) = ended().take() {
        let_go(m, ped);
    }
    let invincible = fly().as_ref().is_some_and(|f| f.opts.invincible);
    shield(m, invincible);
    let mut guard = fly();
    if guard.is_none() {
        return;
    }
    // Out of free play: flight ends.
    if crate::story::active(m) || !crate::net::joined() {
        let ped = guard.take().and_then(|f| f.ped);
        drop(guard);
        if let Some(ped) = ped {
            let_go(m, ped);
        }
        return;
    }
    let Some(f) = guard.as_mut() else { return };
    let now = Instant::now();
    let dt = f.last.replace(now).map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
    if crate::tp::busy() {
        return;
    }
    let Some(me) = game::player_ped(m) else { return };
    if let Some(old) = f.ped.replace(me).filter(|old| *old != me) {
        // A new character (a new look): the old one is let go.
        let_go(m, old);
    }
    if !crate::tp::alive(m, me) || game::in_any_vehicle(m, me) != Some(false) {
        return;
    }
    hold_still(m, me);
    if f.hold || keys_taken() {
        return;
    }
    let push = push(m, &f.opts);
    if push.none() {
        return;
    }
    let (Some(view), Some(at)) = (crate::sky_cam::view(m), game::coords(m, me)) else { return };
    let d = step(push, view.pitch, view.heading, f.opts.speed, dt);
    let to = Vector3::new(at.x + d[0], at.y + d[1], at.z + d[2]);
    if [to.x, to.y, to.z].iter().all(|c| c.is_finite()) {
        let _ = world::set_coords_no_offset(m, me, to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_PI_2;

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn forward_follows_the_heading() {
        let w = Push { forward: 1.0, ..Push::default() };
        // North at heading 0; west at a quarter turn counter-clockwise.
        assert!(near(step(w, 0.0, 0.0, 10.0, 0.1), [0.0, 1.0, 0.0]));
        assert!(near(step(w, 0.0, FRAC_PI_2, 10.0, 0.1), [-1.0, 0.0, 0.0]));
    }

    #[test]
    fn forward_climbs_with_the_camera() {
        let w = Push { forward: 1.0, ..Push::default() };
        assert!(near(step(w, FRAC_PI_2, 0.0, 10.0, 0.1), [0.0, 0.0, 1.0]));
    }

    #[test]
    fn sideways_and_up_are_level_and_slower() {
        let d = Push { right: 1.0, ..Push::default() };
        // East of a camera looking north, even looking down.
        assert!(near(step(d, -1.0, 0.0, 10.0, 0.1), [0.5, 0.0, 0.0]));
        let up = Push { up: -1.0, ..Push::default() };
        assert!(near(step(up, 0.0, 0.0, 10.0, 0.1), [0.0, 0.0, -0.5]));
    }

    #[test]
    fn shift_wins_over_ctrl() {
        let both = Push { forward: 1.0, fast: true, slow: true, ..Push::default() };
        assert!(near(step(both, 0.0, 0.0, 10.0, 0.1), [0.0, 4.0, 0.0]));
        let slow = Push { forward: 1.0, slow: true, ..Push::default() };
        assert!(near(step(slow, 0.0, 0.0, 10.0, 0.1), [0.0, 0.6, 0.0]));
    }

    #[test]
    fn a_stall_is_not_a_long_jump() {
        let w = Push { forward: 1.0, ..Push::default() };
        assert!(near(step(w, 0.0, 0.0, 10.0, 5.0), [0.0, 1.0, 0.0]));
        assert!(near(step(w, 0.0, 0.0, 10.0, -1.0), [0.0, 0.0, 0.0]));
    }

    #[test]
    fn speeds_out_of_range_are_refused() {
        assert_eq!(speed(None), Ok(DEFAULT_SPEED));
        assert_eq!(speed(Some(30.0)), Ok(30.0));
        assert!(speed(Some(0.0)).is_err());
        assert!(speed(Some(f64::NAN)).is_err());
        assert!(speed(Some(1000.0)).is_err());
    }
}
