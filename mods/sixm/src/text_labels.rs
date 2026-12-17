//! `text3d.set(list)`: words standing at places in the world (a building's
//! name over its door), drawn like a resource's names over players
//! (`nameplates.set`'s plain names, in their colour with a dark edge).
//!
//! Each resource has its own list; the nearest within their range are
//! drawn, at most [`MOST_DRAWN`]. Drawn where egui draws; the game's own
//! rectangles don't draw them. Seen through walls: the game is not asked
//! whether something stands between (no native for a point is confirmed).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use larp_mod_api::{Args, Mod, Vector3, game, natives as n};
use mlua::{Table, Value};

/// Words per resource.
pub const MOST: usize = 512;
/// Drawn at once.
const MOST_DRAWN: usize = 32;
const LONGEST: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub at: [f32; 3],
    pub text: String,
    pub color: [u8; 3],
    pub range: f32,
}

#[derive(Default)]
struct State {
    by_owner: BTreeMap<String, Vec<Label>>,
    /// Something was drawn last frame (so an empty frame clears it once).
    drew: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// `{ {x, y, z, text, color = {r, g, b}?, range?}, ... }`
pub fn parse(list: &Table) -> mlua::Result<Vec<Label>> {
    let mut out = Vec::new();
    for item in list.sequence_values::<Table>() {
        let t = item?;
        let num = |k: &str| -> mlua::Result<f32> {
            match t.get::<Value>(k)? {
                Value::Number(v) => Ok(v as f32),
                Value::Integer(v) => Ok(v as f32),
                _ => Err(mlua::Error::runtime(format!("text3d.set: a label needs a number {k}"))),
            }
        };
        let at = [num("x")?, num("y")?, num("z")?];
        if !at.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
            return Err(mlua::Error::runtime("text3d.set: not a place"));
        }
        let text: String = t.get("text")?;
        let text: String = text.chars().filter(|c| !c.is_control()).take(LONGEST).collect();
        if text.trim().is_empty() {
            return Err(mlua::Error::runtime("text3d.set: a label needs text"));
        }
        let color = match t.get::<Option<Table>>("color")? {
            None => [255, 255, 255],
            Some(c) => {
                let part = |i: i64| -> mlua::Result<u8> {
                    let v: f64 = c.get(i)?;
                    if !(0.0..=255.0).contains(&v) {
                        return Err(mlua::Error::runtime("text3d.set: colours are 0 to 255"));
                    }
                    Ok(v as u8)
                };
                [part(1)?, part(2)?, part(3)?]
            }
        };
        let range = match t.get::<Value>("range")? {
            Value::Nil => 20.0,
            _ => num("range")?,
        };
        if !(1.0..=500.0).contains(&range) {
            return Err(mlua::Error::runtime("text3d.set: range is 1 to 500 m"));
        }
        if out.len() >= MOST {
            return Err(mlua::Error::runtime("text3d.set: at most 512"));
        }
        out.push(Label { at, text, color, range });
    }
    Ok(out)
}

/// `owner`'s labels are now `list` (empty: none).
pub fn set(owner: &str, list: Vec<Label>) {
    let mut guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let s = guard.get_or_insert_with(State::default);
    if list.is_empty() {
        s.by_owner.remove(owner);
    } else {
        s.by_owner.insert(owner.to_owned(), list);
    }
}

pub fn release(owner: &str) {
    set(owner, Vec::new());
}

pub fn stop() {
    *STATE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Each frame: the nearest labels, placed on the screen.
pub fn draw(m: &Mod) {
    let mut guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(s) = guard.as_mut() else { return };
    let mut plates = Vec::new();
    let hidden = crate::map_visibility::open() || !crate::world::screen_faded_in(m);
    if !hidden && !s.by_owner.is_empty() {
        let here = game::player_ped(m).and_then(|p| game::coords(m, p));
        if let Some(here) = crate::killer_cam::eye().or(here) {
            let mut near: Vec<(f32, &Label)> = s.by_owner.values().flatten()
                .map(|l| (here.distance(Vector3::new(l.at[0], l.at[1], l.at[2])), l))
                .filter(|(d, l)| *d <= l.range)
                .collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, l) in near.into_iter().take(MOST_DRAWN) {
                let (mut x, mut y) = (f32::NAN, f32::NAN);
                let at = Vector3::new(l.at[0], l.at[1], l.at[2]);
                let on = m.call(n::GET_SCREEN_COORD_FROM_WORLD_COORD, &Args::new().vector(at).ptr(&mut x).ptr(&mut y))
                    .is_some_and(|r| r.bool());
                if on && crate::nameplates::projected(x, y) {
                    plates.push(crate::ui::plates::Plate {
                        x,
                        y,
                        name: l.text.clone(),
                        id: 0,
                        scale: 1.0,
                        opacity: 1.0,
                        health: None,
                        armour: None,
                        voice: crate::ui::plates::Voice::Quiet,
                        tag: None,
                        plain: Some(l.color),
                        lettering: crate::ui::plates::Lettering::default(),
                        label: false,
                        label_colour: None,
                    });
                }
            }
        }
    }
    if plates.is_empty() && !s.drew {
        return;
    }
    s.drew = !plates.is_empty();
    drop(guard);
    crate::ui::show_texts(m, plates);
}
