//! F9's `armourprobe [amount]`: which native gives a ped armour in this build.
//!
//! The armour a ped wears can be read (`crate::world::armour`), but nothing
//! in the native list is named for setting it. The unnamed PED natives whose
//! place and slots fit are [`CANDIDATES`] (from `catalog.tsv`): three that sit
//! where the setters starting `SET_PED_A` are, between `SET_PED_ACCURACY` and
//! `SET_PED_AS_GROUP_LEADER`, and one beside `_ADD_PED_STAY_OUT_VOLUME`. The
//! probe calls each on the player's own character in turn, reads the armour
//! back on the next frames, and says which one changed it. Not checked in the
//! game: none of them is known to be safe to call; the probe is only run by
//! someone who types it.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Mod, game};

/// The candidates, with whether the amount goes in as a float (`q q f i`)
/// or a whole number (`q q i`).
pub const CANDIDATES: [(u64, bool); 4] = [
    (0xC3357AF4A6E5DEC9, true),
    (0x3A50383585BB93AA, false),
    (0x344739AAF8F29535, false),
    (0x3CA1D725E547A8A6, false),
];
/// How long the armour has to change after a call.
const WAIT: Duration = Duration::from_millis(500);

struct Probe {
    amount: f32,
    next: usize,
    before: Option<f32>,
    called: Option<Instant>,
    found: Vec<String>,
}

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
static LAST: Mutex<Option<String>> = Mutex::new(None);

fn probe() -> MutexGuard<'static, Option<Probe>> {
    PROBE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_armour(m: &Mod) -> Option<f32> {
    game::player_ped(m).and_then(|me| crate::world::armour(m, me))
}

pub fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    if args.first() == Some(&"status") {
        return Ok(LAST.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_else(|| "armourprobe: not run yet".into()));
    }
    let amount = match args.first() {
        Some(a) => a.parse::<f32>().ok().filter(|a| a.is_finite() && (1.0..=1000.0).contains(a)).ok_or("armourprobe [1-1000|status]")?,
        None => 50.0,
    };
    let before = now_armour(m).ok_or("armourprobe: the armour can't be read here")?;
    *probe() = Some(Probe { amount, next: 0, before: Some(before), called: None, found: Vec::new() });
    Ok(format!("armourprobe: armour {before:.1}; trying {} natives, `armourprobe status` for the answer", CANDIDATES.len()))
}

pub fn tick(m: &Mod) {
    let mut guard = probe();
    let Some(p) = guard.as_mut() else { return };
    let Some(me) = game::player_ped(m) else { return };
    if let Some(when) = p.called {
        let (hash, _) = CANDIDATES[p.next];
        let now = crate::world::armour(m, me);
        let changed = matches!((p.before, now), (Some(a), Some(b)) if (a - b).abs() > 0.01);
        if !changed && when.elapsed() < WAIT {
            return;
        }
        if changed {
            p.found.push(format!("{hash:016X} ({:.1} -> {:.1})", p.before.unwrap_or(0.0), now.unwrap_or(0.0)));
        }
        p.before = now;
        p.next += 1;
        p.called = None;
        if p.next == CANDIDATES.len() {
            let text = if p.found.is_empty() {
                "armourprobe: none of them changed the armour".to_owned()
            } else {
                format!("armourprobe: the armour was changed by {}", p.found.join(", "))
            };
            m.log(&text);
            *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(text);
            *guard = None;
        }
        return;
    }
    let (hash, float) = CANDIDATES[p.next];
    // A second candidate must move the armour away from what the first left.
    let amount = if p.before.is_some_and(|b| (b - p.amount).abs() < 0.01) { p.amount / 2.0 } else { p.amount };
    let args = if float { Args::new().guid(me).float(amount).bool(false) } else { Args::new().guid(me).int(amount as i32) };
    let _ = m.call(hash, &args);
    p.called = Some(Instant::now());
}

/// sixm unloading: a probe half done stops.
pub fn stop() {
    *probe() = None;
}
