//! `rings.set(list)`: flat rings lying at places in the world (where a door
//! or a spot to stand in is), `lines3d.set(list)`: straight lines between
//! places in the world (a developer's axes on a car), and `hint.set(text)`:
//! one line of help in the top left corner ("Press Y to ..."). All drawn
//! where egui draws.
//!
//! No native that draws a marker is confirmed for this game, so a ring is
//! the outline of a circle on the flat at its height, each point put on the
//! screen with `GET_SCREEN_COORD_FROM_WORLD_COORD` (as `text3d` places its
//! words) and joined by lines. Seen through walls, as `text3d` is.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use larp_mod_api::{Args, Mod, Vector3, game, natives as n};
use mlua::{Table, Value};
use sixm_egui::egui;

/// Rings per resource.
pub const MOST: usize = 128;
/// Drawn at once.
const MOST_DRAWN: usize = 8;
/// Points round a ring.
const POINTS: usize = 24;
/// Longest hint, in characters.
const LONGEST_HINT: usize = 120;
/// Lines per resource, and drawn at once (the nearest by their middle).
pub const MOST_LINES: usize = 1024;
const MOST_LINES_DRAWN: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub from: [f32; 3],
    pub to: [f32; 3],
    pub color: [u8; 4],
    pub range: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ring {
    pub at: [f32; 3],
    pub radius: f32,
    pub color: [u8; 4],
    pub range: f32,
}

/// A ring as placed on the screen this frame: its points (0 to 1 across and
/// down; `None` where a point is off the screen or behind) and its colour.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub points: Vec<Option<(f32, f32)>>,
    pub color: [u8; 4],
}

#[derive(Default)]
struct State {
    rings: BTreeMap<String, Vec<Ring>>,
    lines: BTreeMap<String, Vec<Line>>,
    /// Each resource's hint, and the order they were set in (the last shows).
    hints: Vec<(String, String)>,
    /// What to paint this frame.
    shapes: Vec<Shape>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(State::default))
}

/// `{ {x, y, z, radius?, color = {r, g, b, a?}?, range?}, ... }`
pub fn parse(list: &Table) -> mlua::Result<Vec<Ring>> {
    let mut out = Vec::new();
    for item in list.sequence_values::<Table>() {
        let t = item?;
        let num = |k: &str, default: Option<f32>| -> mlua::Result<f32> {
            match t.get::<Value>(k)? {
                Value::Number(v) => Ok(v as f32),
                Value::Integer(v) => Ok(v as f32),
                Value::Nil if default.is_some() => Ok(default.unwrap_or_default()),
                _ => Err(mlua::Error::runtime(format!("rings.set: a ring needs a number {k}"))),
            }
        };
        let at = [num("x", None)?, num("y", None)?, num("z", None)?];
        if !at.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
            return Err(mlua::Error::runtime("rings.set: not a place"));
        }
        let radius = num("radius", Some(1.0))?;
        if !(0.1..=50.0).contains(&radius) {
            return Err(mlua::Error::runtime("rings.set: radius is 0.1 to 50 m"));
        }
        let range = num("range", Some(30.0))?;
        if !(1.0..=200.0).contains(&range) {
            return Err(mlua::Error::runtime("rings.set: range is 1 to 200 m"));
        }
        let color = match t.get::<Option<Table>>("color")? {
            None => [255, 255, 255, 200],
            Some(c) => {
                let part = |i: i64, default: f64| -> mlua::Result<u8> {
                    let v: f64 = c.get::<Option<f64>>(i)?.unwrap_or(default);
                    if !(0.0..=255.0).contains(&v) {
                        return Err(mlua::Error::runtime("rings.set: colours are 0 to 255"));
                    }
                    Ok(v as u8)
                };
                [part(1, -1.0)?, part(2, -1.0)?, part(3, -1.0)?, part(4, 200.0)?]
            }
        };
        if out.len() >= MOST {
            return Err(mlua::Error::runtime("rings.set: at most 128"));
        }
        out.push(Ring { at, radius, color, range });
    }
    Ok(out)
}

/// `{ {x1, y1, z1, x2, y2, z2, color = {r, g, b, a?}?, range?}, ... }`
pub fn parse_lines(list: &Table) -> mlua::Result<Vec<Line>> {
    let bad = |what: &str| mlua::Error::runtime(format!("lines3d.set: {what}"));
    let mut out = Vec::new();
    for item in list.sequence_values::<Table>() {
        let t = item?;
        let num = |k: &str, default: Option<f32>| -> mlua::Result<f32> {
            match t.get::<Value>(k)? {
                Value::Number(v) => Ok(v as f32),
                Value::Integer(v) => Ok(v as f32),
                Value::Nil if default.is_some() => Ok(default.unwrap_or_default()),
                _ => Err(bad(&format!("a line needs a number {k}"))),
            }
        };
        let from = [num("x1", None)?, num("y1", None)?, num("z1", None)?];
        let to = [num("x2", None)?, num("y2", None)?, num("z2", None)?];
        if !from.iter().chain(&to).all(|v| v.is_finite() && v.abs() < 100_000.0) {
            return Err(bad("not a place"));
        }
        let range = num("range", Some(100.0))?;
        if !(1.0..=500.0).contains(&range) {
            return Err(bad("range is 1 to 500 m"));
        }
        let color = match t.get::<Option<Table>>("color")? {
            None => [255, 255, 255, 255],
            Some(c) => {
                let part = |i: i64, default: f64| -> mlua::Result<u8> {
                    let v: f64 = c.get::<Option<f64>>(i)?.unwrap_or(default);
                    if !(0.0..=255.0).contains(&v) {
                        return Err(bad("colours are 0 to 255"));
                    }
                    Ok(v as u8)
                };
                [part(1, -1.0)?, part(2, -1.0)?, part(3, -1.0)?, part(4, 255.0)?]
            }
        };
        if out.len() >= MOST_LINES {
            return Err(bad("at most 1024"));
        }
        out.push(Line { from, to, color, range });
    }
    Ok(out)
}

/// `owner`'s lines are now `list` (empty: none).
pub fn set_lines(owner: &str, list: Vec<Line>) {
    with(|s| {
        if list.is_empty() {
            s.lines.remove(owner);
        } else {
            s.lines.insert(owner.to_owned(), list);
        }
    });
}

/// A line's middle.
fn middle(l: &Line) -> Vector3 {
    Vector3::new((l.from[0] + l.to[0]) / 2.0, (l.from[1] + l.to[1]) / 2.0, (l.from[2] + l.to[2]) / 2.0)
}

/// `owner`'s rings are now `list` (empty: none).
pub fn set(owner: &str, list: Vec<Ring>) {
    with(|s| {
        if list.is_empty() {
            s.rings.remove(owner);
        } else {
            s.rings.insert(owner.to_owned(), list);
        }
    });
}

/// `owner`'s hint is now `text` (none: taken away). Returns it as kept.
pub fn hint(owner: &str, text: Option<&str>) -> Option<String> {
    let text = text
        .map(|t| t.chars().filter(|c| !c.is_control()).take(LONGEST_HINT).collect::<String>())
        .filter(|t| !t.trim().is_empty());
    with(|s| {
        s.hints.retain(|(o, _)| o != owner);
        if let Some(t) = &text {
            s.hints.push((owner.to_owned(), t.clone()));
        }
    });
    text
}

pub fn release(owner: &str) {
    set(owner, Vec::new());
    set_lines(owner, Vec::new());
    hint(owner, None);
}

pub fn stop() {
    *STATE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Something to paint: rings on the screen or a hint.
pub fn any() -> bool {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|s| !s.shapes.is_empty() || !s.hints.is_empty())
}

/// Each frame: the nearest rings, placed on the screen.
pub fn draw(m: &Mod) {
    let (rings, lines): (Vec<Ring>, Vec<Line>) = {
        let guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(s) = guard.as_ref() else { return };
        if s.rings.is_empty() && s.lines.is_empty() && s.shapes.is_empty() {
            return;
        }
        (s.rings.values().flatten().cloned().collect(), s.lines.values().flatten().cloned().collect())
    };
    let screen = |at: Vector3| {
        let (mut x, mut y) = (f32::NAN, f32::NAN);
        let on = m.call(n::GET_SCREEN_COORD_FROM_WORLD_COORD, &Args::new().vector(at).ptr(&mut x).ptr(&mut y))
            .is_some_and(|r| r.bool());
        (on && crate::nameplates::projected(x, y)).then_some((x, y))
    };
    let mut shapes = Vec::new();
    let hidden = crate::map_visibility::open() || !crate::world::screen_faded_in(m);
    let here = game::player_ped(m).and_then(|p| game::coords(m, p));
    if !hidden && let Some(here) = crate::killer_cam::eye().or(here) {
        let mut near: Vec<(f32, &Ring)> = rings.iter()
            .map(|r| (here.distance(Vector3::new(r.at[0], r.at[1], r.at[2])), r))
            .filter(|(d, r)| *d <= r.range)
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, r) in near.into_iter().take(MOST_DRAWN) {
            let points = (0..POINTS).map(|i| {
                let a = i as f32 / POINTS as f32 * std::f32::consts::TAU;
                screen(Vector3::new(r.at[0] + r.radius * a.cos(), r.at[1] + r.radius * a.sin(), r.at[2]))
            }).collect::<Vec<_>>();
            if points.iter().any(Option::is_some) {
                shapes.push(Shape { points, color: r.color });
            }
        }
        // A line is a shape of two points: both ends on the screen, or none.
        let mut near: Vec<(f32, &Line)> = lines.iter()
            .map(|l| (here.distance(middle(l)), l))
            .filter(|(d, l)| *d <= l.range)
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, l) in near.into_iter().take(MOST_LINES_DRAWN) {
            let ends = (
                screen(Vector3::new(l.from[0], l.from[1], l.from[2])),
                screen(Vector3::new(l.to[0], l.to[1], l.to[2])),
            );
            if let (Some(a), Some(b)) = ends {
                shapes.push(Shape { points: vec![Some(a), Some(b)], color: l.color });
            }
        }
    }
    with(|s| s.shapes = shapes);
}

/// Paints this frame's rings and the hint on `ui`'s screen.
pub fn paint(ui: &egui::Ui) {
    let (shapes, hint) = {
        let guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(s) = guard.as_ref() else { return };
        (s.shapes.clone(), s.hints.last().map(|(_, t)| t.clone()))
    };
    let screen = ui.max_rect();
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Background, egui::Id::new("sixm_world_rings")));
    let place = |(x, y): (f32, f32)| egui::pos2(screen.min.x + x * screen.width(), screen.min.y + y * screen.height());
    for shape in &shapes {
        let [r, g, b, a] = shape.color;
        let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgba_unmultiplied(r, g, b, a));
        // A ring closes on itself; a line's two points are joined once.
        let joins = if shape.points.len() == 2 { 1 } else { shape.points.len() };
        for (i, from) in shape.points.iter().enumerate().take(joins) {
            let to = &shape.points[(i + 1) % shape.points.len()];
            if let (Some(from), Some(to)) = (from, to) {
                painter.line_segment([place(*from), place(*to)], stroke);
            }
        }
    }
    if let Some(text) = hint {
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("sixm_hint")));
        let font = egui::FontId::proportional(16.0);
        let galley = painter.layout(text, font, egui::Color32::WHITE, (screen.width() * 0.3).max(200.0));
        let at = screen.min + egui::vec2(24.0, 24.0);
        let rect = egui::Rect::from_min_size(at, galley.size() + egui::vec2(20.0, 14.0));
        painter.rect_filled(rect, 4.0, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 200));
        painter.galley(at + egui::vec2(10.0, 7.0), galley, egui::Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_and_bad_ones_raise() {
        let lua = mlua::Lua::new();
        let list: Table = lua.load("return {{x1=1, y1=2, z1=3, x2=4, y2=5, z2=6, color={255, 0, 0}}, {x1=0, y1=0, z1=0, x2=0, y2=0, z2=1, range=20}}").eval().unwrap();
        let lines = parse_lines(&list).unwrap();
        assert_eq!(lines[0], Line { from: [1.0, 2.0, 3.0], to: [4.0, 5.0, 6.0], color: [255, 0, 0, 255], range: 100.0 });
        assert_eq!(lines[1].range, 20.0);
        let bad: Table = lua.load("return {{x1=1, y1=2, z1=3, x2=4, y2=5}}").eval().unwrap();
        assert!(parse_lines(&bad).is_err());
        let far: Table = lua.load("return {{x1=1, y1=2, z1=3, x2=4, y2=5, z2=6, range=600}}").eval().unwrap();
        assert!(parse_lines(&far).is_err());
    }

    #[test]
    fn a_resources_lines_go_when_it_stops() {
        stop();
        set_lines("a", vec![Line { from: [0.0; 3], to: [1.0; 3], color: [255; 4], range: 10.0 }]);
        assert_eq!(with(|s| s.lines.len()), 1);
        release("a");
        assert!(with(|s| s.lines.is_empty()));
        stop();
    }

    #[test]
    fn the_last_hint_set_shows_and_each_resource_keeps_one() {
        stop();
        assert_eq!(hint("a", Some("Press Y to enter")), Some("Press Y to enter".to_owned()));
        hint("b", Some("Press Y to leave"));
        hint("a", Some("Press Y to sit"));
        let last = with(|s| s.hints.clone());
        assert_eq!(last, vec![("b".to_owned(), "Press Y to leave".to_owned()), ("a".to_owned(), "Press Y to sit".to_owned())]);
        assert_eq!(hint("b", Some("  ")), None, "blank takes it away");
        release("a");
        assert!(with(|s| s.hints.is_empty()));
        stop();
    }
}
