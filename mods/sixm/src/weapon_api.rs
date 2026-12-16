//! `weapon.give`, `weapon.has`, `weapon.ammo`, `weapon.set_ammo`,
//! `weapon.select`, `weapon.remove` and `weapon.remove_all`: a client script gives its own
//! character weapons and ammo and takes them away, as a server's inventory
//! decides. Only the player's own character, so nothing here reaches another
//! player.
//!
//! Giving uses the same call as the weapons resource's picker
//! ([`crate::world::give_weapon`], checked live: 119 of the 168 weapons
//! arrive that way, with no ammo) and [`crate::world::equip`]'s check.
//! Ammo goes by the weapon's ammo type (`GET_PED_AMMO_TYPE_FROM_WEAPON`,
//! `GET_PED_AMMO_BY_TYPE`, `SET_PED_AMMO_BY_TYPE`): named in the native list
//! and their slots agree, but not checked in the game yet.
//!
//! Nothing in the native list is named for taking a weapon away. The unnamed
//! natives whose place in the table and slots fit are [`REMOVE_CANDIDATES`]
//! and [`REMOVE_ALL_CANDIDATES`]; until F9 `weaponprobe` has shown which one
//! works and [`REMOVE`] / [`REMOVE_ALL`] are set to it, the two functions
//! return false with a reason and call nothing.
//!
//! `weapon.select` puts a weapon the character carries in its hand with
//! `SET_CURRENT_PED_WEAPON` (checked live for a carried weapon, as
//! [`crate::world::equip`] uses it); bare hands go the same way, as the
//! character always carries them. Bare hands that way are not checked in the
//! game yet: F9 `selectprobe` tries it and reads the hand back.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, game, natives as n};

/// The native that takes one weapon away (ped, weapon), once confirmed.
pub const REMOVE: Option<u64> = None;
/// The native that takes every weapon away (ped), once confirmed.
pub const REMOVE_ALL: Option<u64> = None;
/// After `_REMOVE_WEAPON_FROM_PED_BY_GUID`, slots `v i` -> `q`.
pub const REMOVE_CANDIDATES: [u64; 1] = [0x097C22FBD51D88D4];
/// The WEAPON natives near the `REMOVE_` ones that take only a ped (`v`).
pub const REMOVE_ALL_CANDIDATES: [u64; 5] =
    [0xB556764C21EF8306, 0xA8BD90BA1AD47A73, 0xF5297C699B69D355, 0x0FD5071A3B9FCF98, 0xBC9EDC58F7E8F587];

/// A weapon a script named: 1 to 8 hex digits (optional `0x`), not 0 or bare hands.
pub fn parse(hex: &str) -> Result<u32, &'static str> {
    let t = hex.trim_start_matches("0x");
    if t.is_empty() || t.len() > 8 {
        return Err("weapon: 1 to 8 hex digits");
    }
    let w = u32::from_str_radix(t, 16).map_err(|_| "weapon: not a hex hash")?;
    if w == 0 || u64::from(w) == crate::world::UNARMED {
        return Err("weapon: not a weapon");
    }
    Ok(w)
}

/// What to put in hand: a weapon as [`parse`] takes it, or bare hands
/// (`"unarmed"`, `"fists"` or their hash).
pub fn parse_hand(name: &str) -> Result<u32, &'static str> {
    let t = name.trim_start_matches("0x").to_ascii_lowercase();
    if t == "unarmed" || t == "fists" || u32::from_str_radix(&t, 16).is_ok_and(|w| u64::from(w) == crate::world::UNARMED) {
        return Ok(crate::world::UNARMED as u32);
    }
    parse(name)
}

/// Puts `weapon` in `ped`'s hand: false when the character doesn't carry it
/// (nothing is given).
pub fn select(m: &Mod, ped: Guid, weapon: u32) -> bool {
    crate::world::equip(m, ped, u64::from(weapon), false)
}

static SELECTED: Mutex<Option<(u32, u64)>> = Mutex::new(None);

/// F9's `selectprobe [weapon hex|unarmed|status]`: puts the weapon (default
/// bare hands) in hand with [`select`] and keeps what was held before;
/// `status` reads the hand now, to see whether it changed.
pub fn select_command(m: &Mod, args: &[&str]) -> Result<String, String> {
    let ped = me(m).ok_or("selectprobe: needs free roam and alive")?;
    let now = crate::world::weapon(m, ped);
    if args.first() == Some(&"status") {
        let Some((asked, before)) = *SELECTED.lock().unwrap_or_else(PoisonError::into_inner) else {
            return Ok("selectprobe: not run yet".into());
        };
        let text = format!(
            "selectprobe: asked {asked:08x}; held {before:08x} before, {now:08x} now: {}",
            if now == u64::from(asked) { "it worked" } else { "not changed" }
        );
        m.log(&text);
        return Ok(text);
    }
    let weapon = parse_hand(args.first().copied().unwrap_or("unarmed"))?;
    let carried = select(m, ped, weapon);
    *SELECTED.lock().unwrap_or_else(PoisonError::into_inner) = Some((weapon, now));
    Ok(format!("selectprobe: held {now:08x}; asked {weapon:08x} (carried: {carried}); `selectprobe status` in a moment for the answer"))
}

/// Our own character, when weapons may change: in free roam and alive.
pub fn me(m: &Mod) -> Option<Guid> {
    let ped = game::player_ped(m)?;
    if crate::story::active(m) || crate::combat::dead() || crate::world::is_dead(m, ped) {
        return None;
    }
    Some(ped)
}

pub fn has(m: &Mod, ped: Guid, weapon: u32) -> bool {
    m.call(n::HAS_PED_GOT_WEAPON, &Args::new().guid(ped).int(weapon as i32).int(0).bool(false)).is_some_and(|r| r.bool())
}

pub fn give(m: &Mod, ped: Guid, weapon: u32) {
    if !has(m, ped, weapon) {
        crate::world::give_weapon(m, ped, weapon);
    }
}

fn ammo_type(m: &Mod, ped: Guid, weapon: u32) -> Option<i32> {
    m.call(n::GET_PED_AMMO_TYPE_FROM_WEAPON, &Args::new().guid(ped).int(weapon as i32)).map(|r| r.int()).filter(|t| *t != 0)
}

pub fn ammo(m: &Mod, ped: Guid, weapon: u32) -> Option<i32> {
    let t = ammo_type(m, ped, weapon)?;
    m.call(n::GET_PED_AMMO_BY_TYPE, &Args::new().guid(ped).int(t)).map(|r| r.int())
}

pub fn set_ammo(m: &Mod, ped: Guid, weapon: u32, amount: i32) -> bool {
    let Some(t) = ammo_type(m, ped, weapon) else { return false };
    m.call(n::SET_PED_AMMO_BY_TYPE, &Args::new().guid(ped).int(t).int(amount).int(0)).is_some()
}

fn call_remove(m: &Mod, hash: u64, ped: Guid, weapon: u32) -> bool {
    m.call(hash, &Args::new().guid(ped).int(weapon as i32)).is_some()
}

fn call_remove_all(m: &Mod, hash: u64, ped: Guid) -> bool {
    m.call(hash, &Args::new().guid(ped)).is_some()
}

pub fn remove(m: &Mod, ped: Guid, weapon: u32) -> Result<bool, &'static str> {
    let hash = REMOVE.ok_or("not confirmed in this build yet")?;
    Ok(call_remove(m, hash, ped, weapon))
}

pub fn remove_all(m: &Mod, ped: Guid) -> Result<bool, &'static str> {
    let hash = REMOVE_ALL.ok_or("not confirmed in this build yet")?;
    Ok(call_remove_all(m, hash, ped))
}

// ---------------------------------------------------------------- F9 weaponprobe

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    /// Waiting for the weapon to arrive.
    Give,
    /// Trying REMOVE_CANDIDATES[i] (one weapon).
    One(usize),
    /// Trying REMOVE_ALL_CANDIDATES[i].
    All(usize),
}

struct Probe {
    weapon: u32,
    step: Step,
    since: Instant,
    called: bool,
    lines: Vec<String>,
}

const WAIT: Duration = Duration::from_millis(600);
const GIVE_WAIT: Duration = Duration::from_secs(3);

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
static LAST: Mutex<Option<String>> = Mutex::new(None);

fn probe() -> MutexGuard<'static, Option<Probe>> {
    PROBE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// F9's `weaponprobe [weapon hex|status]`: gives the weapon (default the
/// pistol), sets its ammo and reads it back, then tries each candidate for
/// taking one weapon and every weapon away, giving it back between tries.
pub fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    if args.first() == Some(&"status") {
        return Ok(LAST.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_else(|| "weaponprobe: not run yet".into()));
    }
    let weapon = parse(args.first().copied().unwrap_or("362c337e"))?;
    let ped = me(m).ok_or("weaponprobe: needs free roam and alive")?;
    give(m, ped, weapon);
    *probe() = Some(Probe { weapon, step: Step::Give, since: Instant::now(), called: false, lines: Vec::new() });
    Ok("weaponprobe: started; `weaponprobe status` for the answer".into())
}

fn finish(m: &Mod, p: &Probe) {
    let text = format!("weaponprobe: {}", p.lines.join("; "));
    m.log(&text);
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(text);
}

fn next(step: Step) -> Option<Step> {
    match step {
        Step::Give => Some(Step::One(0)),
        Step::One(i) if i + 1 < REMOVE_CANDIDATES.len() => Some(Step::One(i + 1)),
        Step::One(_) => Some(Step::All(0)),
        Step::All(i) if i + 1 < REMOVE_ALL_CANDIDATES.len() => Some(Step::All(i + 1)),
        Step::All(_) => None,
    }
}

pub fn tick(m: &Mod) {
    let mut guard = probe();
    let Some(p) = guard.as_mut() else { return };
    let Some(ped) = me(m) else { return };
    let held = has(m, ped, p.weapon);
    match p.step {
        Step::Give => {
            if !held && p.since.elapsed() < GIVE_WAIT {
                return;
            }
            if !held {
                p.lines.push(format!("{:08x} did not arrive", p.weapon));
                finish(m, p);
                *guard = None;
                return;
            }
            let before = ammo(m, ped, p.weapon);
            let set = set_ammo(m, ped, p.weapon, 37);
            let after = ammo(m, ped, p.weapon);
            p.lines.push(format!("given; ammo {before:?}, set 37: {set}, now {after:?}"));
        }
        Step::One(_) | Step::All(_) => {
            if !p.called {
                if !held {
                    // Not back yet after the last try.
                    if p.since.elapsed() < GIVE_WAIT {
                        return;
                    }
                    p.lines.push("could not give it back; stopped".into());
                    finish(m, p);
                    *guard = None;
                    return;
                }
                let done = match p.step {
                    Step::One(i) => call_remove(m, REMOVE_CANDIDATES[i], ped, p.weapon),
                    Step::All(i) => call_remove_all(m, REMOVE_ALL_CANDIDATES[i], ped),
                    Step::Give => false,
                };
                p.called = true;
                p.since = Instant::now();
                if !done {
                    p.lines.push(format!("{} refused", hash_of(p.step)));
                } else {
                    return;
                }
            } else if held && p.since.elapsed() < WAIT {
                return;
            } else {
                p.lines.push(format!("{} {}", hash_of(p.step), if held { "kept it" } else { "TOOK IT AWAY" }));
                if !held {
                    give(m, ped, p.weapon);
                }
            }
        }
    }
    match next(p.step) {
        Some(s) => {
            p.step = s;
            p.called = false;
            p.since = Instant::now();
        }
        None => {
            finish(m, p);
            *guard = None;
        }
    }
}

fn hash_of(step: Step) -> String {
    match step {
        Step::One(i) => format!("remove {:016X}", REMOVE_CANDIDATES[i]),
        Step::All(i) => format!("remove all {:016X}", REMOVE_ALL_CANDIDATES[i]),
        Step::Give => "give".into(),
    }
}

/// sixm unloading: a probe half done stops.
pub fn stop() {
    *probe() = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_weapon_hash() {
        assert_eq!(parse("362c337e"), Ok(0x362c337e));
        assert_eq!(parse("0x13A8DC79"), Ok(0x13a8dc79));
        assert!(parse("").is_err());
        assert!(parse("0").is_err());
        assert!(parse("5595784f").is_err());
        assert!(parse("123456789").is_err());
        assert!(parse("zz").is_err());
    }

    #[test]
    fn bare_hands_or_a_weapon_in_hand() {
        assert_eq!(parse_hand("unarmed"), Ok(0x5595784f));
        assert_eq!(parse_hand("Fists"), Ok(0x5595784f));
        assert_eq!(parse_hand("0x5595784F"), Ok(0x5595784f));
        assert_eq!(parse_hand("362c337e"), Ok(0x362c337e));
        assert!(parse_hand("0").is_err());
        assert!(parse_hand("kick").is_err());
    }

    #[test]
    fn the_probe_walks_every_candidate_once() {
        let mut s = Step::Give;
        let mut seen = 0;
        while let Some(t) = next(s) {
            s = t;
            seen += 1;
        }
        assert_eq!(seen, REMOVE_CANDIDATES.len() + REMOVE_ALL_CANDIDATES.len());
    }
}
