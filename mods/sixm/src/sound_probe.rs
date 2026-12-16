//! F9's `soundprobe`: which native plays one of the game's interface sounds
//! (a sound name in a sound set) in this build, for `sound.play`.
//!
//! Nothing in the native list is named for playing a sound. The unnamed AUDIO
//! natives that take two strings and return nothing are [`CANDIDATES`] (from
//! `catalog.tsv`), in three shapes: a sound id then the two strings
//! (`i q q`), the two strings then a whole number (`q q i`), or only the two
//! strings (`q q`). A sound can't be read back, so the person testing listens:
//! `soundprobe <n> <name> <set>` calls candidate `n` once, and
//! `soundprobe heard <n>` says it played, which lets `sound.play` use it for
//! the rest of the session. Not checked in the game: none of them is known to
//! be safe to call, and the sound names of this game aren't known either; the
//! probe is only run by someone who types it.

use std::sync::{Mutex, PoisonError};

use larp_mod_api::{Args, Mod};

/// How a candidate takes its arguments.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// `i q q`: a sound id (-1: none), the name, the set.
    IdNameSet,
    /// `q q i`: the name, the set, then 0.
    NameSetInt,
    /// `q q`: the name, the set.
    NameSet,
}

pub const CANDIDATES: [(u64, Shape); 12] = [
    (0x79D1FF578D38C62B, Shape::IdNameSet),
    (0xCF10B9349B27F688, Shape::IdNameSet),
    (0x6ABE55C01B13BF23, Shape::IdNameSet),
    (0x5B7B50A4B51DBB0F, Shape::IdNameSet),
    (0x76135DBC8D4B5FD5, Shape::IdNameSet),
    (0xD7E6EB2F7F2ABEB3, Shape::NameSetInt),
    (0x89BDC75BE9528797, Shape::NameSetInt),
    (0xAADF1C2C629B28BF, Shape::NameSetInt),
    (0x6BF04F17565BE3E1, Shape::NameSetInt),
    (0x1CEEAF1D4D21C514, Shape::NameSetInt),
    (0x114F718A70422197, Shape::NameSet),
    (0x16949799D9A3FD3A, Shape::NameSet),
];

/// The native that plays a sound, once the probe has named it in the game.
/// None: not checked yet.
const PLAYER: Option<(u64, Shape)> = None;
/// The candidate someone heard in this session, for [`player`].
static HEARD: Mutex<Option<(u64, Shape)>> = Mutex::new(None);

/// The native `sound.play` calls, or none known.
pub fn player() -> Option<(u64, Shape)> {
    PLAYER.or_else(|| *HEARD.lock().unwrap_or_else(PoisonError::into_inner))
}

/// The arguments for `shape`.
pub fn args(shape: Shape, name: &str, set: &str) -> Args {
    match shape {
        Shape::IdNameSet => Args::new().int(-1).str(name).str(set),
        Shape::NameSetInt => Args::new().str(name).str(set).int(0),
        Shape::NameSet => Args::new().str(name).str(set),
    }
}

/// Plays `name` from `set` with the known native; false when there is none
/// or the call failed.
pub fn play(m: &Mod, name: &str, set: &str) -> bool {
    let Some((hash, shape)) = player() else { return false };
    m.call(hash, &args(shape, name, set)).is_some()
}

fn candidate(text: &str) -> Result<(u64, Shape), String> {
    text.parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| CANDIDATES.get(i).copied())
        .ok_or_else(|| format!("soundprobe: a candidate from 1 to {}", CANDIDATES.len()))
}

pub fn command(m: &Mod, args_in: &[&str]) -> Result<String, String> {
    match args_in {
        [] => Ok(format!(
            "soundprobe: {} candidates. `soundprobe <n> <name> <set>` plays one; `soundprobe heard <n>` if it did",
            CANDIDATES.len()
        )),
        ["status"] => Ok(match player() {
            Some((hash, _)) => format!("soundprobe: sounds play with {hash:016X}"),
            None => "soundprobe: none heard yet".into(),
        }),
        ["heard", n] => {
            let (hash, shape) = candidate(n)?;
            *HEARD.lock().unwrap_or_else(PoisonError::into_inner) = Some((hash, shape));
            let text = format!("soundprobe: {hash:016X} ({shape:?}) plays sounds; sound.play uses it until the game restarts");
            m.log(&text);
            Ok(text)
        }
        [n, name, set] => {
            let (hash, shape) = candidate(n)?;
            if m.call(hash, &args(shape, name, set)).is_none() {
                return Err(format!("soundprobe: {hash:016X} could not be called"));
            }
            Ok(format!("soundprobe: called {hash:016X} ({shape:?}) with {name} / {set}; heard it? `soundprobe heard {n}`"))
        }
        _ => Err("soundprobe [status | <n> <name> <set> | heard <n>]".into()),
    }
}

#[test]
fn candidates_are_numbered_from_one() {
    assert_eq!(candidate("1").unwrap(), CANDIDATES[0]);
    assert_eq!(candidate("12").unwrap(), CANDIDATES[11]);
    assert!(candidate("0").is_err() && candidate("13").is_err() && candidate("x").is_err());
    assert_eq!(args(Shape::IdNameSet, "a", "b").slots().len(), 3);
    assert_eq!(args(Shape::NameSetInt, "a", "b").slots().len(), 3);
    assert_eq!(args(Shape::NameSet, "a", "b").slots().len(), 2);
}
