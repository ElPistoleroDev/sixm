//! `props.hide(x, y, z, radius, model)` and `props.show(...)`: the game's own
//! world objects of one model near a place are hidden (and shown again), as a
//! server that removes props from the map needs. What a resource hid is shown
//! again when it stops.
//!
//! Not checked in the game. `CREATE_MODEL_HIDE` and `REMOVE_MODEL_HIDE` are
//! named in the native list with an entity first, but the title's own
//! argument slots (`catalog.tsv`: `v f q i i` and `v f q i`) are a place, a
//! radius, a 64-bit model and two flags (one to show again). What the flags
//! mean is not known: F9's `prophide` tries them, so one look in the game
//! settles which ones work, and [`FLAGS`] is then set to them.

use std::sync::{Mutex, MutexGuard, PoisonError};

use larp_mod_api::{Args, Mod, Vector3, game, natives as n};

/// The two flags `props.hide` uses until a look in the game says otherwise.
pub const FLAGS: (bool, bool) = (true, false);

#[derive(Clone, Debug, PartialEq)]
struct Hide {
    owner: String,
    at: [f32; 3],
    radius: f32,
    model: u64,
}

static HIDDEN: Mutex<Vec<Hide>> = Mutex::new(Vec::new());
/// Hides whose resource stopped: shown again at the next tick.
static ENDED: Mutex<Vec<Hide>> = Mutex::new(Vec::new());

fn hidden() -> MutexGuard<'static, Vec<Hide>> {
    HIDDEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A place, radius and model a script gave, checked.
pub fn checked(x: f32, y: f32, z: f32, radius: f32, model: &str) -> Result<([f32; 3], f32, u64), &'static str> {
    if ![x, y, z].iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
        return Err("props: not a place");
    }
    if !radius.is_finite() || !(0.1..=500.0).contains(&radius) {
        return Err("props: radius 0.1 to 500 m");
    }
    let model = u64::from_str_radix(model.trim_start_matches("0x"), 16).map_err(|_| "props: not a model hash")?;
    if model == 0 {
        return Err("props: not a model hash");
    }
    Ok(([x, y, z], radius, model))
}

fn create(m: &Mod, at: [f32; 3], radius: f32, model: u64, flags: (bool, bool)) -> bool {
    let at = Vector3::new(at[0], at[1], at[2]);
    m.call(n::CREATE_MODEL_HIDE, &Args::new().vector(at).float(radius).u64(model).bool(flags.0).bool(flags.1)).is_some()
}

fn remove(m: &Mod, at: [f32; 3], radius: f32, model: u64, flag: bool) -> bool {
    let at = Vector3::new(at[0], at[1], at[2]);
    m.call(n::REMOVE_MODEL_HIDE, &Args::new().vector(at).float(radius).u64(model).bool(flag)).is_some()
}

/// `owner` hides `model` within `radius` of `at`. False where the game refused.
pub fn hide(m: &Mod, owner: &str, at: [f32; 3], radius: f32, model: u64) -> bool {
    if !create(m, at, radius, model, FLAGS) {
        return false;
    }
    let h = Hide { owner: owner.to_owned(), at, radius, model };
    let mut list = hidden();
    if !list.contains(&h) {
        list.push(h);
    }
    true
}

/// Shows `model` within `radius` of `at` again.
pub fn show(m: &Mod, owner: &str, at: [f32; 3], radius: f32, model: u64) -> bool {
    hidden().retain(|h| !(h.owner == owner && h.at == at && h.radius == radius && h.model == model));
    remove(m, at, radius, model, FLAGS.0)
}

/// What `owner` hid is shown again at the next tick.
pub fn release(owner: &str) {
    let mut list = hidden();
    let mut ended = ENDED.lock().unwrap_or_else(PoisonError::into_inner);
    ended.extend(list.iter().filter(|h| h.owner == owner).cloned());
    list.retain(|h| h.owner != owner);
}

pub fn tick(m: &Mod) {
    let ended = std::mem::take(&mut *ENDED.lock().unwrap_or_else(PoisonError::into_inner));
    for h in ended {
        let _ = remove(m, h.at, h.radius, h.model, FLAGS.0);
    }
}

/// sixm unloading: everything hidden is shown again.
pub fn stop(m: &Mod) {
    let all: Vec<Hide> = hidden().drain(..).collect();
    for h in all {
        let _ = remove(m, h.at, h.radius, h.model, FLAGS.0);
    }
    tick(m);
}

/// F9's `prophide <model hex> [radius] [flag1 flag2]` and `propshow <model hex>
/// [radius] [flag]`, at the player: to learn in one look which flags hide a
/// prop.
pub fn command(m: &Mod, show_again: bool, args: &[&str]) -> Result<String, String> {
    let usage = if show_again { "propshow <model hex> [radius] [0/1]" } else { "prophide <model hex> [radius] [0/1] [0/1]" };
    let model = args.first().ok_or(usage)?;
    let radius = match args.get(1) {
        Some(r) => r.parse::<f32>().map_err(|_| usage)?,
        None => 10.0,
    };
    let flag = |i: usize, default: bool| match args.get(i) {
        Some(&"1") => Ok(true),
        Some(&"0") => Ok(false),
        None => Ok(default),
        Some(_) => Err(usage),
    };
    let here = game::player_ped(m).and_then(|p| game::coords(m, p)).ok_or("no player")?;
    let (at, radius, model) = checked(here.x, here.y, here.z, radius, model)?;
    let done = if show_again {
        remove(m, at, radius, model, flag(2, FLAGS.0)?)
    } else {
        create(m, at, radius, model, (flag(2, FLAGS.0)?, flag(3, FLAGS.1)?))
    };
    m.log(&format!("props: {} {model:016x} within {radius} m: {}", if show_again { "show" } else { "hide" }, if done { "called" } else { "refused" }));
    if done {
        Ok(format!("{} {model:016x} within {radius} m: called; look whether it went", if show_again { "show" } else { "hide" }))
    } else {
        Err("the game refused the call".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_place_a_radius_and_a_model() {
        assert!(checked(1.0, 2.0, 3.0, 10.0, "0x3d45e1e69ec09232").is_ok());
        assert!(checked(f32::NAN, 2.0, 3.0, 10.0, "3d45e1e69ec09232").is_err());
        assert!(checked(1.0, 2.0, 3.0, 0.0, "3d45e1e69ec09232").is_err());
        assert!(checked(1.0, 2.0, 3.0, 10.0, "nope").is_err());
        assert!(checked(1.0, 2.0, 3.0, 10.0, "0").is_err());
    }
}
