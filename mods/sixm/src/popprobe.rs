//! F9's `popprobe`: which native stops the game making its own traffic and
//! people, so they need not be deleted.
//!
//! With a server's `ambient = false` the game's two population caps are at 0
//! (`_SET_VEHICLE_DENSITY_MULTIPLIER_CAP`, `_SET_MAX_AMBIENT_PED_DENSITY_MULTIPLIER`,
//! both checked in the game), and still it makes vehicles: `sweep` counted
//! them coming within reach every second (2026-12-16). The other natives that
//! may stop it are in [`CANDIDATES`]; none is checked in the game, so none is
//! called unless someone types `popprobe <name> on`. While the probe runs it
//! counts, once a second, the game's own vehicles and people that are new
//! within [`REACH`] of the player, per switch setting ("phase"), so the rates
//! with a candidate on and off can be compared. Stand still while comparing:
//! walking or driving brings vehicles into reach by itself.

use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, game, natives as n};

/// The candidates: name, and what `on` calls (`off` undoes it).
pub const CANDIDATES: [(&str, &str); 5] = [
    ("frame", "every frame, the six per-frame density multipliers at 0 (vehicles, random vehicles, parked, people, ambient people, scenario people)"),
    ("road", "DISABLE_AMBIENT_ROAD_POPULATION(true, true) once; off: ENABLE_AMBIENT_ROAD_POPULATION()"),
    ("boats", "SET_RANDOM_BOATS(false); off: SET_RANDOM_BOATS(true)"),
    ("trains", "SET_RANDOM_TRAINS(false); off: SET_RANDOM_TRAINS(true)"),
    ("cops", "SET_CREATE_RANDOM_COPS(false); off: SET_CREATE_RANDOM_COPS(true)"),
];
const FRAME: usize = 0;
/// As far as `sweep` counts.
const REACH: f32 = 300.0;
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// Past phases kept for the report.
const PAST_MOST: usize = 8;

struct Phase {
    label: String,
    since: Instant,
    vehicles: u32,
    people: u32,
}

impl Phase {
    fn new(label: String, now: Instant) -> Self {
        Self { label, since: now, vehicles: 0, people: 0 }
    }

    fn line(&self, now: Instant) -> String {
        let secs = now.saturating_duration_since(self.since).as_secs_f32();
        let per_min = |count: u32| if secs >= 1.0 { count as f32 * 60.0 / secs } else { 0.0 };
        format!(
            "{}: {:.0} s, {} new vehicles ({:.1}/min), {} new people ({:.1}/min)",
            self.label,
            secs,
            self.vehicles,
            per_min(self.vehicles),
            self.people,
            per_min(self.people)
        )
    }
}

struct Probe {
    on: [bool; CANDIDATES.len()],
    phase: Phase,
    past: VecDeque<String>,
    looked: Option<Instant>,
    /// Within reach at the last look; `None` before the first.
    vehicles: Option<HashSet<Guid>>,
    people: Option<HashSet<Guid>>,
}

impl Probe {
    fn label(&self) -> String {
        let on: Vec<&str> = CANDIDATES.iter().zip(self.on).filter(|(_, on)| *on).map(|((name, _), _)| *name).collect();
        if on.is_empty() { "none on".into() } else { format!("on: {}", on.join(" ")) }
    }

    /// The setting changed: the phase so far is kept, a new one begins.
    fn next_phase(&mut self, now: Instant) -> String {
        let done = self.phase.line(now);
        self.past.push_back(done.clone());
        while self.past.len() > PAST_MOST {
            self.past.pop_front();
        }
        self.phase = Phase::new(self.label(), now);
        done
    }
}

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);

fn probe() -> MutexGuard<'static, Option<Probe>> {
    PROBE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Calls what switching candidate `i` on or off asks of the game. The
/// per-frame one is called from [`tick`] while on.
fn apply(m: &Mod, i: usize, on: bool) {
    let _ = match (CANDIDATES[i].0, on) {
        ("road", true) => m.call(n::DISABLE_AMBIENT_ROAD_POPULATION, &Args::new().bool(true).bool(true)),
        ("road", false) => m.call(n::ENABLE_AMBIENT_ROAD_POPULATION, &Args::new()),
        ("boats", on) => m.call(n::SET_RANDOM_BOATS, &Args::new().bool(!on)),
        ("trains", on) => m.call(n::SET_RANDOM_TRAINS, &Args::new().bool(!on)),
        ("cops", on) => m.call(n::SET_CREATE_RANDOM_COPS, &Args::new().bool(!on)),
        _ => None,
    };
}

const USAGE: &str = "popprobe [status] | popprobe <frame|road|boats|trains|cops> on|off | popprobe off (all off, and the count stops)";

pub fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    let now = Instant::now();
    let mut guard = probe();
    match args {
        [] | ["status"] => {}
        ["off"] => {
            let Some(p) = guard.take() else { return Ok("popprobe: not running".into()) };
            for (i, on) in p.on.into_iter().enumerate() {
                if on {
                    apply(m, i, false);
                }
            }
            let mut out = format!("popprobe: all off, count stopped\n{}", p.phase.line(now));
            for line in p.past.iter().rev() {
                out += &format!("\n{line}");
            }
            m.log(&format!("popprobe: stopped; last phase {}", p.phase.line(now)));
            return Ok(out);
        }
        [name, state @ ("on" | "off")] => {
            let i = CANDIDATES.iter().position(|(c, _)| c == name).ok_or(USAGE)?;
            let on = *state == "on";
            let p = guard.get_or_insert_with(|| fresh(now));
            if p.on[i] != on {
                p.on[i] = on;
                apply(m, i, on);
                let done = p.next_phase(now);
                m.log(&format!("popprobe: {name} {state} ({}); the phase before: {done}", CANDIDATES[i].1));
            }
        }
        _ => return Err(USAGE.into()),
    }
    let p = guard.get_or_insert_with(|| fresh(now));
    let mut out = format!(
        "popprobe (stand still; compare the rates; `sweep` counts vehicles too)\nnow {}\nbefore:",
        p.phase.line(now)
    );
    if p.past.is_empty() {
        out += " none";
    }
    for line in p.past.iter().rev() {
        out += &format!("\n  {line}");
    }
    out += "\ncandidates (none checked in the game):";
    for ((name, what), on) in CANDIDATES.iter().zip(p.on) {
        out += &format!("\n  {name} [{}]: {what}", if on { "on" } else { "off" });
    }
    Ok(out)
}

fn fresh(now: Instant) -> Probe {
    Probe {
        on: [false; CANDIDATES.len()],
        phase: Phase::new("none on".into(), now),
        past: VecDeque::new(),
        looked: None,
        vehicles: None,
        people: None,
    }
}

/// The game's own (population type 1 to 6) within reach of `here`.
fn games_own_near(m: &Mod, all: Option<Vec<Guid>>, here: larp_mod_api::Vector3, me: Guid) -> Option<HashSet<Guid>> {
    Some(
        all?.into_iter()
            .filter(|g| *g != me)
            .filter(|g| game::coords(m, *g).is_some_and(|c| c.distance(here) < REACH))
            .collect(),
    )
}

/// How many of `now` were not in `before`, and are the game's own.
fn count_new(m: &Mod, before: Option<&HashSet<Guid>>, now: &HashSet<Guid>) -> u32 {
    let Some(before) = before else { return 0 };
    now.iter()
        .filter(|g| !before.contains(*g))
        .filter(|g| crate::race::games_own(m.call(n::GET_ENTITY_POPULATION_TYPE, &Args::new().guid(**g)).map(|r| r.int())))
        .count() as u32
}

pub fn tick(m: &Mod) {
    let mut guard = probe();
    let Some(p) = guard.as_mut() else { return };
    if p.on[FRAME] {
        crate::world::no_ambient_this_frame(m);
    }
    let now = Instant::now();
    if p.looked.is_some_and(|t| now.saturating_duration_since(t) < LOOK_EVERY) {
        return;
    }
    p.looked = Some(now);
    let Some(me) = game::player_ped(m) else { return };
    let Some(here) = game::coords(m, me) else { return };
    if let Some(near) = games_own_near(m, crate::pool::vehicles(), here, me) {
        p.phase.vehicles += count_new(m, p.vehicles.as_ref(), &near);
        p.vehicles = Some(near);
    }
    if let Some(near) = games_own_near(m, crate::pool::peds(), here, me) {
        p.phase.people += count_new(m, p.people.as_ref(), &near);
        p.people = Some(near);
    }
}

/// sixm unloading: whatever the probe switched is put back.
pub fn stop(m: &Mod) {
    if let Some(p) = probe().take() {
        for (i, on) in p.on.into_iter().enumerate() {
            if on {
                apply(m, i, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phase_says_its_rate_per_minute() {
        let t = Instant::now();
        let mut phase = Phase::new("none on".into(), t);
        phase.vehicles = 30;
        phase.people = 3;
        assert_eq!(phase.line(t + Duration::from_secs(60)), "none on: 60 s, 30 new vehicles (30.0/min), 3 new people (3.0/min)");
        assert_eq!(phase.line(t), "none on: 0 s, 30 new vehicles (0.0/min), 3 new people (0.0/min)");
    }

    #[test]
    fn switching_a_candidate_starts_a_new_phase_and_keeps_the_old() {
        let t = Instant::now();
        let mut p = fresh(t);
        p.phase.vehicles = 4;
        p.on[2] = true;
        p.on[FRAME] = true;
        p.next_phase(t + Duration::from_secs(10));
        assert_eq!(p.phase.label, "on: frame boats");
        assert_eq!(p.phase.vehicles, 0);
        assert_eq!(p.past.len(), 1);
        assert!(p.past[0].starts_with("none on: 10 s, 4 new vehicles"));
        for _ in 0..PAST_MOST + 3 {
            p.next_phase(t);
        }
        assert_eq!(p.past.len(), PAST_MOST);
    }

    #[test]
    fn every_candidate_has_a_unique_name() {
        let names: HashSet<&str> = CANDIDATES.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.len(), CANDIDATES.len());
        assert_eq!(CANDIDATES[FRAME].0, "frame");
    }
}
