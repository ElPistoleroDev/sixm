//! `player_alpha(id, value?)`: how see-through a player's character is here,
//! as a resource asks (255 solid, 0 not seen). It is asked again every frame,
//! as the race ghosts are: a character made again for that player (they came
//! back into range, changed character) is see-through at once too.
//!
//! Each resource's asks are its own: the last resource to ask for a player
//! wins, and when it lets go (`nil`, or it stops) the character goes back to
//! solid. Only what this module set is undone.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use larp_mod_api::{Guid, Mod, game, script::entity};

/// One player's ask.
struct Ask {
    owner: String,
    alpha: i32,
    /// The player is us: our own character, not a copy of someone's.
    own: bool,
    /// The character it was last set on, to make solid again.
    on: Option<Guid>,
}

#[derive(Default)]
struct State {
    asks: BTreeMap<u32, Ask>,
    /// Characters to make solid again (let go of, or another made since).
    undo: Vec<Guid>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A value a script gave: 0 to 255, or None to let go. Others are refused.
pub fn alpha_value(value: Option<f64>) -> Result<Option<i32>, &'static str> {
    match value {
        None => Ok(None),
        Some(v) if v.is_finite() && (0.0..=255.0).contains(&v) => Ok(Some(v.round() as i32)),
        Some(_) => Err("player_alpha: 0 to 255, or nil to let go"),
    }
}

/// `owner` asks for player `id` (`own`: that is us) at `alpha`, or lets go.
pub fn ask(owner: &str, id: u32, own: bool, alpha: Option<i32>) {
    let mut s = state();
    let s = s.get_or_insert_with(State::default);
    match alpha {
        Some(alpha) => {
            let on = s.asks.get(&id).and_then(|a| a.on);
            s.asks.insert(id, Ask { owner: owner.to_owned(), alpha, own, on });
        }
        None => {
            if let Some(a) = s.asks.remove(&id)
                && let Some(g) = a.on
            {
                s.undo.push(g);
            }
        }
    }
}

/// What `owner` asked for goes (it stopped, or its start failed).
pub fn release(owner: &str) {
    let mut s = state();
    let Some(s) = s.as_mut() else { return };
    let gone: Vec<u32> = s.asks.iter().filter(|(_, a)| a.owner == owner).map(|(&id, _)| id).collect();
    for id in gone {
        if let Some(g) = s.asks.remove(&id).and_then(|a| a.on) {
            s.undo.push(g);
        }
    }
}

/// Every ask goes: off the server, or sixm unloading. The characters are
/// made solid again at once.
pub fn stop(m: &Mod) {
    let Some(s) = state().take() else { return };
    for g in s.undo.into_iter().chain(s.asks.into_values().filter_map(|a| a.on)) {
        if crate::world::exists(m, g) {
            let _ = entity::reset_entity_alpha(m, g);
        }
    }
}

pub fn tick(m: &Mod) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    for g in std::mem::take(&mut s.undo) {
        if crate::world::exists(m, g) {
            let _ = entity::reset_entity_alpha(m, g);
        }
    }
    let mut undo = Vec::new();
    for (&id, a) in s.asks.iter_mut() {
        let ped = if a.own { game::player_ped(m) } else { crate::puppets::ped_of(id) };
        let ped = ped.filter(|&p| crate::world::exists(m, p));
        if a.on.is_some() && a.on != ped {
            undo.extend(a.on);
        }
        a.on = ped;
        if let Some(p) = ped {
            let _ = entity::set_entity_alpha(m, p, a.alpha, false);
        }
    }
    for g in undo {
        if crate::world::exists(m, g) {
            let _ = entity::reset_entity_alpha(m, g);
        }
    }
    if s.asks.is_empty() && s.undo.is_empty() {
        *guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_0_to_255_or_nil() {
        assert_eq!(alpha_value(None), Ok(None));
        assert_eq!(alpha_value(Some(0.0)), Ok(Some(0)));
        assert_eq!(alpha_value(Some(255.0)), Ok(Some(255)));
        assert_eq!(alpha_value(Some(127.6)), Ok(Some(128)));
        assert!(alpha_value(Some(-1.0)).is_err());
        assert!(alpha_value(Some(256.0)).is_err());
        assert!(alpha_value(Some(f64::NAN)).is_err());
    }
}
