//! `map.location`: the street at a place and another one close by, usually
//! the one that crosses it, as the game writes them, in the language the
//! player's game is set to.
//!
//! `GET_STREET_NAME_AT_COORD` (title+0x445D900 -> 0x4486500) looks at up
//! to 10 of the closest road nodes within 40 m and writes two 32-bit text
//! labels: the street's, and the first different one's among those nodes, 0
//! without. Nothing known says the two must meet, so the second may be a
//! parallel or nearby road. VISE read that from the title's code
//! (letilav0/VISE, MIT, `docs/re-deep/zones-pathfind-scripts-1.0.2.1.md`,
//! build `1.0.2.1`); the slots agree with our catalog (`v q q`). No code is
//! taken from it. The words are the label's in the title's loaded texts
//! ([`crate::game_text`]). Not checked in the game yet: `mod sixm location`
//! shows the labels and the words, to compare with the map.
//!
//! The area has no known way in: the title has no `GET_NAME_OF_ZONE`, and
//! what its zone natives take and give is not known well enough to call them.

use larp_mod_api::{Args, Mod, Vector3, game, natives as n};

/// What the game calls a place; `None` where it has no name, or the name's
/// text isn't loaded. `cross` is another street close by, usually the one
/// that crosses.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Names {
    pub(crate) street: Option<String>,
    pub(crate) cross: Option<String>,
}

/// Whether this build has the native, and its texts can be read.
pub(crate) fn supported(m: &Mod) -> bool {
    m.native_exists(n::GET_STREET_NAME_AT_COORD) && crate::game_text::readable()
}

/// The labels of the street at `at` and of the other one close by.
fn labels(m: &Mod, at: Vector3) -> Option<(u32, u32)> {
    // Four bytes are written to each; the rest is room to spare until this
    // has been seen in the game.
    let (mut street, mut cross) = ([0u32; 4], [0u32; 4]);
    let args = Args::new().vector(at).ptr(street.as_mut_ptr()).ptr(cross.as_mut_ptr());
    m.call(n::GET_STREET_NAME_AT_COORD, &args)?;
    Some((street[0], cross[0]))
}

/// The names of two labels, each by `words`.
fn names((street, cross): (u32, u32), words: impl Fn(u32) -> Option<String>) -> Names {
    let name = |label: u32| {
        if label == 0 {
            return None;
        }
        words(label).filter(|w| !w.trim().is_empty())
    };
    Names {
        street: name(street),
        cross: if cross == street { None } else { name(cross) },
    }
}

/// The names at `at`, or where the player's own ped is. `None` without a
/// ped, or if the game can't be asked.
pub(crate) fn look(m: &Mod, at: Option<Vector3>) -> Option<Names> {
    let at = match at {
        Some(at) => at,
        None => game::coords(m, game::player_ped(m)?)?,
    };
    Some(names(labels(m, at)?, crate::game_text::get))
}

/// `mod sixm location [x y z]`: what the game gives for a place, to check it
/// against the map.
pub(crate) fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    let at = match args {
        [] => game::player_ped(m).and_then(|p| game::coords(m, p)).ok_or("no player")?,
        [x, y, z] => {
            let number = |w: &str| {
                w.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite() && v.abs() <= 100_000.0)
                    .ok_or_else(|| format!("`{w}` is no coordinate"))
            };
            Vector3::new(number(x)?, number(y)?, number(z)?)
        }
        _ => return Err("location [x y z]".into()),
    };
    if !supported(m) {
        return Err("this build's street names can't be read".into());
    }
    let (street, cross) = labels(m, at).ok_or("the game could not be asked")?;
    let found = names((street, cross), crate::game_text::get);
    let language = m
        .native_exists(n::GET_CURRENT_LANGUAGE)
        .then(|| m.call(n::GET_CURRENT_LANGUAGE, &Args::new()))
        .flatten()
        .map_or_else(|| "?".to_owned(), |r| format!("{:#x}", r.0[0]));
    let line = format!(
        "location {at}: street {street:08x} {:?} | cross {cross:08x} {:?} | game language {language}",
        found.street, found.cross
    );
    m.log(&line);
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(label: u32) -> Option<String> {
        match label {
            1 => Some("Ocean Drive".into()),
            2 => Some("5th Street".into()),
            3 => Some(" ".into()),
            _ => None,
        }
    }

    #[test]
    fn a_label_without_words_is_no_name() {
        let street = Some("Ocean Drive".to_owned());
        let cross = Some("5th Street".to_owned());
        assert_eq!(names((1, 2), words), Names { street: street.clone(), cross });
        assert_eq!(names((1, 0), words), Names { street: street.clone(), cross: None });
        // The same street is not another one.
        assert_eq!(names((1, 1), words), Names { street, cross: None });
        // Open country, a text that isn't loaded, an empty one.
        assert_eq!(names((0, 0), words), Names::default());
        assert_eq!(names((9, 3), words), Names::default());
    }

    #[test]
    fn no_label_is_never_looked_up() {
        assert_eq!(names((0, 0), |_| panic!("asked for label 0")), Names::default());
    }
}
