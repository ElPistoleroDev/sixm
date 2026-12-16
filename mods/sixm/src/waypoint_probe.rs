//! F9's `waypointprobe`: which native sets the map's waypoint in this build.
//!
//! The native list names the waypoint's reader (`_GET_WAYPOINT_COORDS`,
//! `IS_WAYPOINT_ACTIVE`) and `SET_WAYPOINT_OFF`, but nothing that sets one.
//! The MAP namespace has three unnamed natives that take one place and give
//! nothing back ([`CANDIDATES`], from `catalog.tsv`). The probe calls each in
//! turn with a point 50 m north of the player, reads the waypoint back on the
//! next frames, and says which one put it there. Not checked in the game:
//! none of the three is known to be safe to call; the probe is only run by
//! someone who types it.
//!
//! Scripts set the waypoint with `map.waypoint` through [`setter`]: the
//! native named in [`SETTER`] once it is checked in the game, until then
//! only one the probe saw work in this session.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Mod, Vector3, game, natives as n, script::map};

/// MAP natives with the slots `v -> -`.
pub const CANDIDATES: [u64; 3] = [0x0261F9CB4CC307DC, 0x559F02CA6A239557, 0xE4F44DDCE5829C34];
/// The native that sets the waypoint, once the probe has named it in the
/// game. None: not checked yet.
const SETTER: Option<u64> = None;
/// What the probe found in this session, for [`setter`].
static SEEN: Mutex<Option<u64>> = Mutex::new(None);

/// The native `map.waypoint` calls with a place, or none known.
pub fn setter() -> Option<u64> {
    SETTER.or_else(|| *SEEN.lock().unwrap_or_else(PoisonError::into_inner))
}

/// How long a waypoint has to show up after a call.
const WAIT: Duration = Duration::from_millis(500);

struct Probe {
    next: usize,
    point: Vector3,
    called: Option<Instant>,
    found: Vec<u64>,
}

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
static LAST: Mutex<Option<String>> = Mutex::new(None);

fn probe() -> MutexGuard<'static, Option<Probe>> {
    PROBE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the waypoint is within 2 m of `p` across the map.
fn at(m: &Mod, p: Vector3) -> bool {
    let active = m.call(n::IS_WAYPOINT_ACTIVE, &Args::new()).map(|r| r.int());
    active == Some(1) && map::get_waypoint_coords(m).is_some_and(|w| (w.x - p.x).hypot(w.y - p.y) < 2.0)
}

pub fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    if args.first() == Some(&"status") {
        return Ok(LAST.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_else(|| "waypointprobe: not run yet".into()));
    }
    let here = game::player_ped(m).and_then(|p| game::coords(m, p)).ok_or("no player")?;
    let _ = map::set_waypoint_off(m);
    *probe() = Some(Probe { next: 0, point: Vector3::new(here.x, here.y + 50.0, here.z), called: None, found: Vec::new() });
    Ok("waypointprobe: trying 3 natives; `waypointprobe status` for the answer".into())
}

pub fn tick(m: &Mod) {
    let mut guard = probe();
    let Some(p) = guard.as_mut() else { return };
    if let Some(when) = p.called {
        let hash = CANDIDATES[p.next];
        if at(m, p.point) {
            p.found.push(hash);
        } else if when.elapsed() < WAIT {
            return;
        }
        let _ = map::set_waypoint_off(m);
        p.next += 1;
        p.called = None;
        if p.next == CANDIDATES.len() {
            let found: Vec<String> = p.found.iter().map(|h| format!("{h:016X}")).collect();
            let text = if found.is_empty() {
                "waypointprobe: none of the three set the waypoint".to_owned()
            } else {
                format!("waypointprobe: the waypoint was set by {}", found.join(", "))
            };
            m.log(&text);
            if let Some(&hash) = p.found.first() {
                *SEEN.lock().unwrap_or_else(PoisonError::into_inner) = Some(hash);
            }
            *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(text);
            *guard = None;
        }
        return;
    }
    let _ = m.call(CANDIDATES[p.next], &Args::new().vector(p.point));
    p.called = Some(Instant::now());
}

/// sixm unloading: a probe half done stops.
pub fn stop() {
    *probe() = None;
}
