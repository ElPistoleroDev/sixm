//! `screen.effect(name)` and `screen.effect_stop(name?)`: the game's full
//! screen effects (post effects), played by their tag, as a resource asks.
//! What a resource played is stopped when it stops.
//!
//! Not checked in the game: `_ANIMPOSTFX_PLAY_TAG` and `_ANIMPOSTFX_STOP_TAG`
//! take one int, taken here to be the tag name's hash; which tags this build
//! has is not known yet.

use std::sync::{Mutex, MutexGuard, PoisonError};

use larp_mod_api::{Mod, script::graphics};

use crate::script_markers::joaat;

/// Who played which tag, until stopped.
static PLAYING: Mutex<Vec<(String, i32)>> = Mutex::new(Vec::new());
/// Tags to stop at the next tick (their resource stopped).
static ENDED: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn playing() -> MutexGuard<'static, Vec<(String, i32)>> {
    PLAYING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A tag as a script names it: its name, or its hash as a number.
pub fn tag(name: &str) -> Result<i32, &'static str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err("screen.effect: name an effect");
    }
    Ok(joaat(name) as i32)
}

/// Plays `tag` for `owner`. False where the game refused it.
pub fn play(m: &Mod, owner: &str, tag: i32) -> bool {
    if graphics::animpostfx_play_tag(m, tag).is_none() {
        return false;
    }
    let mut p = playing();
    if !p.iter().any(|(o, t)| o == owner && *t == tag) {
        p.push((owner.to_owned(), tag));
    }
    true
}

/// Stops `tag`, or (None) every effect `owner` played.
pub fn stop(m: &Mod, owner: &str, tag: Option<i32>) -> bool {
    let tags: Vec<i32> = {
        let mut p = playing();
        let mine: Vec<i32> = p.iter().filter(|(o, t)| o == owner && tag.is_none_or(|w| w == *t)).map(|(_, t)| *t).collect();
        p.retain(|(o, t)| !(o == owner && tag.is_none_or(|w| w == *t)));
        match tag {
            Some(t) if mine.is_empty() => vec![t],
            _ => mine,
        }
    };
    tags.into_iter().all(|t| graphics::animpostfx_stop_tag(m, t).is_some())
}

/// What `owner` played stops at the next tick.
pub fn release(owner: &str) {
    let mut p = playing();
    let mut ended = ENDED.lock().unwrap_or_else(PoisonError::into_inner);
    ended.extend(p.iter().filter(|(o, _)| o == owner).map(|(_, t)| *t));
    p.retain(|(o, _)| o != owner);
}

pub fn tick(m: &Mod) {
    let ended = std::mem::take(&mut *ENDED.lock().unwrap_or_else(PoisonError::into_inner));
    for t in ended {
        let _ = graphics::animpostfx_stop_tag(m, t);
    }
}

/// sixm unloading: every effect a resource played stops.
pub fn stop_all(m: &Mod) {
    let tags: Vec<i32> = playing().drain(..).map(|(_, t)| t).collect();
    for t in tags {
        let _ = graphics::animpostfx_stop_tag(m, t);
    }
    tick(m);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_named() {
        assert!(tag("").is_err());
        assert!(tag(&"x".repeat(65)).is_err());
        assert_eq!(tag("Some_Effect"), tag("some_effect"));
    }
}
