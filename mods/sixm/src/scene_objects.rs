//! `scene.objects(list)`: objects a resource places in the world, made by
//! each game for itself (nothing is sent between players: the server gives
//! every player's script the same list). Each one stands at its place, turned
//! as asked (heading, and pitch and roll), held still unless asked not to, with
//! or without collision, while the player is near; it goes when the player is
//! far, when the list drops it, and when the resource stops. An entry with an
//! `id` keeps its object when a new list moves or turns it.
//!
//! `scene.object_at(reach?, width?)`: which of a resource's own objects is in
//! the middle of the screen. Worked out from the places we asked for and the
//! camera's line (no shape tests: they are not checked in this game yet), then
//! the nearest that our player can see.
//!
//! Made the way held items are ([`crate::held`]): CREATE_OBJECT never says
//! what it made, so what is found at that very place with that model and
//! belongs to us is the one. Not checked in the game yet for objects standing
//! in the world rather than in a hand.
//!
//! Costs: each object made is a game entity. At most [`MOST_MADE`] are made at
//! once (all resources together; the rest wait until some go), and each tick
//! checks at most [`CHECKS`] of them with the game (three calls each), in turn.
//! Distances are worked out without the game.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, Vector3, game, natives as n};
use mlua::{Table, Value};

/// Objects per resource.
pub const MOST: usize = 512;
/// Objects made at once, all resources together.
pub const MOST_MADE: usize = 256;
/// Made objects checked with the game per tick.
pub const CHECKS: usize = 32;
/// Made within this far of the player (m), and taken away beyond `FAR`.
const NEAR: f32 = 150.0;
const FAR: f32 = 200.0;
const LOADS_WITHIN: Duration = Duration::from_secs(10);
const FOUND_WITHIN: Duration = Duration::from_secs(5);
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// One request to the game per tick.
const APART_IN_TIME: Duration = Duration::from_millis(100);
/// `scene.object_at`: how far it looks when not told, and the range (m).
pub const REACH: f32 = 20.0;
pub const REACH_MAX: f32 = 150.0;
/// `scene.object_at`: how far beside the line an object's place may be (m).
pub const WIDTH: f32 = 1.0;
pub const WIDTH_MAX: f32 = 5.0;
/// Candidates nearest along the line checked for sight, at most.
const PICK_CHECKS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Want {
    pub at: [f32; 3],
    /// Degrees, 0 north, counter-clockwise.
    pub heading: f32,
    /// Degrees, about the object's own sideways and forward axes.
    pub pitch: f32,
    pub roll: f32,
    pub model: u64,
    pub collision: bool,
    pub frozen: bool,
    /// The script's own key for it: a new list keeps the object of the same id.
    pub id: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Away,
    Load(Instant),
    Find(Instant),
    Here(Guid),
    Failed(Instant),
}

impl Stage {
    fn made(self) -> bool {
        matches!(self, Stage::Load(_) | Stage::Find(_) | Stage::Here(_))
    }
}

struct Placed {
    want: Want,
    stage: Stage,
    /// Kept by its id with a new place, turn or switches: set again next tick.
    moved: bool,
}

#[derive(Default)]
struct State {
    by_owner: BTreeMap<String, Vec<Placed>>,
    /// Ours that are no longer wanted: asked to go until they are gone.
    leaving: Vec<(Guid, u64)>,
    last_ask: Option<Instant>,
    /// The made object the game's checks go on from next tick.
    check_from: usize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `{ {x=, y=, z=, heading=?, pitch=?, roll=?, model="hex", collision=?, frozen=?, id=?}, ... }`
pub fn parse(list: &Table) -> mlua::Result<Vec<Want>> {
    let mut out = Vec::new();
    for item in list.sequence_values::<Table>() {
        let t = item?;
        let num = |k: &str| -> mlua::Result<f32> {
            match t.get::<Value>(k)? {
                Value::Number(v) => Ok(v as f32),
                Value::Integer(v) => Ok(v as f32),
                _ => Err(mlua::Error::runtime(format!("scene.objects: an object needs a number {k}"))),
            }
        };
        let maybe = |k: &str| -> mlua::Result<f32> {
            match t.get::<Value>(k)? {
                Value::Nil => Ok(0.0),
                _ => num(k),
            }
        };
        let switch = |k: &str| -> mlua::Result<bool> {
            match t.get::<Value>(k)? {
                Value::Nil => Ok(true),
                Value::Boolean(b) => Ok(b),
                _ => Err(mlua::Error::runtime(format!("scene.objects: {k} is true or false"))),
            }
        };
        let at = [num("x")?, num("y")?, num("z")?];
        let (heading, pitch, roll) = (maybe("heading")?, maybe("pitch")?, maybe("roll")?);
        if !at.iter().chain([&heading, &pitch, &roll]).all(|v| v.is_finite() && v.abs() < 100_000.0) {
            return Err(mlua::Error::runtime("scene.objects: not a place"));
        }
        let model = match t.get::<Value>("model")? {
            Value::String(s) => {
                let s = s.to_str()?;
                u64::from_str_radix(s.trim_start_matches("0x"), 16)
                    .ok()
                    .filter(|v| *v != 0)
                    .ok_or_else(|| mlua::Error::runtime(format!("scene.objects: model {s} is not a hex hash")))?
            }
            _ => return Err(mlua::Error::runtime("scene.objects: the model is a hex string")),
        };
        let id = match t.get::<Value>("id")? {
            Value::Nil => None,
            Value::Integer(v) => Some(v),
            Value::Number(v) if v.fract() == 0.0 && v.abs() < 9.0e15 => Some(v as i64),
            _ => return Err(mlua::Error::runtime("scene.objects: an id is a whole number")),
        };
        if id.is_some() && out.iter().any(|w: &Want| w.id == id) {
            return Err(mlua::Error::runtime("scene.objects: two objects with one id"));
        }
        if out.len() >= MOST {
            return Err(mlua::Error::runtime(format!("scene.objects: at most {MOST}")));
        }
        out.push(Want {
            at,
            heading: heading.rem_euclid(360.0),
            pitch: pitch.rem_euclid(360.0),
            roll: roll.rem_euclid(360.0),
            model,
            collision: switch("collision")?,
            frozen: switch("frozen")?,
            id,
        });
    }
    Ok(out)
}

/// The old entry `w` takes over: the same in every way, else (with an id)
/// the made one of the same id and model, moved and turned to `w`.
fn take(old: &mut [Option<Placed>], w: &Want) -> Option<Placed> {
    if let Some(p) = old.iter_mut().find(|p| p.as_ref().is_some_and(|p| p.want == *w)).and_then(Option::take) {
        return Some(p);
    }
    let id = w.id?;
    let slot = old.iter_mut().find(|p| {
        p.as_ref().is_some_and(|p| p.want.id == Some(id) && p.want.model == w.model && matches!(p.stage, Stage::Here(_)))
    })?;
    let mut p = slot.take()?;
    p.want = *w;
    p.moved = true;
    Some(p)
}

/// `owner`'s objects are now `want` (empty: none). Those still asked for stay.
pub fn set(owner: &str, want: Vec<Want>) {
    let mut guard = state();
    let s = guard.get_or_insert_with(State::default);
    let old = s.by_owner.remove(owner).unwrap_or_default();
    let mut old: Vec<Option<Placed>> = old.into_iter().map(Some).collect();
    let mut list = Vec::new();
    for w in want {
        list.push(take(&mut old, &w).unwrap_or(Placed { want: w, stage: Stage::Away, moved: false }));
    }
    for p in old.into_iter().flatten() {
        if let Stage::Here(g) = p.stage {
            s.leaving.push((g, p.want.model));
        }
    }
    if !list.is_empty() {
        s.by_owner.insert(owner.to_owned(), list);
    }
}

/// The resource stopped: its objects go.
pub fn release(owner: &str) {
    set(owner, Vec::new());
}

fn spot(w: &Want) -> Vector3 {
    Vector3::new(w.at[0], w.at[1], w.at[2])
}

fn at_spot(m: &Mod, at: Vector3, model: u64) -> Option<Option<Guid>> {
    let args = Args::new().vector(at).float(1.0).u64(model).bool(false).bool(false).bool(false);
    let g = m.call(n::GET_CLOSEST_OBJECT_OF_TYPE, &args)?.guid();
    Some(g.is_some().then_some(g))
}

fn ours(m: &Mod, g: Guid, model: u64) -> Option<bool> {
    if !crate::world::existence(m, g)? {
        return Some(false);
    }
    Some(crate::world::model_of(m, g)? == model
        && m.call(n::GET_ENTITY_TYPE, &Args::new().guid(g))?.int() == 3
        && m.call(n::DOES_ENTITY_BELONG_TO_THIS_SCRIPT, &Args::new().guid(g).bool(false))?.bool())
}

fn create(m: &Mod, at: Vector3, model: u64) -> bool {
    // As held.rs makes one (title+0x4C129C0's slots).
    let args = Args::new().u64(model).vector(at).bool(false).bool(false).bool(false).bool(false).bool(false)
        .int(0).u64(0).u64(crate::world::ID_BOX);
    m.call(n::CREATE_OBJECT, &args).is_some()
}

/// Turned, held or let go, and its collision, as `w` asks. `fresh`: just
/// made, so collision is only switched when it is to be off.
fn hold(m: &Mod, g: Guid, w: &Want, fresh: bool) {
    if w.pitch == 0.0 && w.roll == 0.0 {
        let _ = crate::world::set_heading(m, g, w.heading);
    } else {
        crate::world::set_rotation(m, g, Vector3::new(w.pitch, w.roll, w.heading));
    }
    let _ = m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(g).bool(w.frozen));
    if !fresh || !w.collision {
        // As skin.rs switches a ped's.
        let _ = m.call(n::SET_ENTITY_COLLISION, &Args::new().guid(g).bool(w.collision).bool(w.collision));
    }
}

/// Which made objects to check with the game this tick: `CHECKS` of
/// `count`, from `from` on. Gives the first and how many, and where the next
/// tick goes on from.
fn turn(from: usize, count: usize) -> (usize, usize, usize) {
    if count == 0 {
        return (0, 0, 0);
    }
    let first = if from < count { from } else { 0 };
    let n = CHECKS.min(count);
    (first, n, (first + n) % count)
}

fn in_turn(k: usize, first: usize, n: usize, count: usize) -> bool {
    count > 0 && (k + count - first) % count < n
}

pub fn tick(m: &Mod) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    s.leaving.retain(|(g, model)| match ours(m, *g, *model) {
        Some(false) => false,
        Some(true) => {
            crate::world::delete_object(m, *g);
            true
        }
        None => true,
    });
    let Some(me) = game::player_ped(m).and_then(|p| game::coords(m, p)) else { return };
    let now = Instant::now();
    let mut may_ask = s.last_ask.is_none_or(|t| now.duration_since(t) >= APART_IN_TIME);
    let mut made = s.by_owner.values().flatten().filter(|p| p.stage.made()).count();
    let here = s.by_owner.values().flatten().filter(|p| matches!(p.stage, Stage::Here(_))).count();
    let (first, checks, next) = turn(s.check_from, here);
    s.check_from = next;
    let mut k = 0;
    let mut leaving = Vec::new();
    for list in s.by_owner.values_mut() {
        for p in list.iter_mut() {
            let at = spot(&p.want);
            let far = at.distance(me);
            p.stage = match p.stage {
                Stage::Here(g) => {
                    let checked = in_turn(k, first, checks, here);
                    k += 1;
                    if far > FAR {
                        leaving.push((g, p.want.model));
                        made = made.saturating_sub(1);
                        Stage::Away
                    } else if p.moved {
                        p.moved = false;
                        let _ = crate::world::set_coords_no_offset(m, g, at);
                        hold(m, g, &p.want, false);
                        Stage::Here(g)
                    } else if checked && ours(m, g, p.want.model) == Some(false) {
                        made = made.saturating_sub(1);
                        Stage::Away
                    } else {
                        Stage::Here(g)
                    }
                }
                Stage::Failed(since) if now.duration_since(since) >= RETRY_AFTER => Stage::Away,
                Stage::Away if far <= NEAR && may_ask && made < MOST_MADE => {
                    made += 1;
                    Stage::Load(now)
                }
                Stage::Load(since) => {
                    if now.duration_since(since) > LOADS_WITHIN {
                        made = made.saturating_sub(1);
                        Stage::Failed(now)
                    } else if !may_ask || !crate::world::load_model(m, p.want.model) {
                        Stage::Load(since)
                    } else if !matches!(at_spot(m, at, p.want.model), Some(None)) {
                        // Something with that model is there already: wait.
                        Stage::Load(since)
                    } else {
                        may_ask = false;
                        s.last_ask = Some(now);
                        if create(m, at, p.want.model) {
                            Stage::Find(now)
                        } else {
                            made = made.saturating_sub(1);
                            Stage::Failed(now)
                        }
                    }
                }
                Stage::Find(since) => match at_spot(m, at, p.want.model) {
                    Some(Some(g)) if ours(m, g, p.want.model) == Some(true) => {
                        hold(m, g, &p.want, true);
                        p.moved = false;
                        Stage::Here(g)
                    }
                    _ if now.duration_since(since) > FOUND_WITHIN => {
                        made = made.saturating_sub(1);
                        Stage::Failed(now)
                    }
                    _ => Stage::Find(since),
                },
                other => other,
            };
        }
    }
    s.leaving.extend(leaving);
}

/// sixm unloading: every object goes now.
pub fn stop(m: &Mod) {
    let mut guard = state();
    let Some(s) = guard.take() else { return };
    for list in s.by_owner.into_values() {
        for p in list {
            if let Stage::Here(g) = p.stage {
                crate::world::delete_object(m, g);
            }
        }
    }
    for (g, _) in s.leaving {
        crate::world::delete_object(m, g);
    }
}

pub fn report() -> String {
    let guard = state();
    let Some(s) = guard.as_ref() else { return "scene objects: none".into() };
    let all: Vec<&Placed> = s.by_owner.values().flatten().collect();
    let here = all.iter().filter(|p| matches!(p.stage, Stage::Here(_))).count();
    let failed = all.iter().filter(|p| matches!(p.stage, Stage::Failed(_))).count();
    let made = all.iter().filter(|p| p.stage.made()).count();
    format!(
        "scene objects: {} asked, {here} here, {made}/{MOST_MADE} made, {failed} failed, {} leaving",
        all.len(),
        s.leaving.len()
    )
}

// ---- scene.object_at

/// A reach or width a call asks for: `default` when left out, else
/// `min` to `max`.
pub fn parse_range(v: Option<f64>, default: f32, min: f32, max: f32, what: &str) -> Result<f32, String> {
    match v {
        None => Ok(default),
        Some(r) if r.is_finite() && (f64::from(min)..=f64::from(max)).contains(&r) => Ok(r as f32),
        Some(_) => Err(format!("scene.object_at: {what} is {min} to {max} m")),
    }
}

/// Rotations are radians in this build (x pitch, z heading; see
/// `world::aim_state`): the way the camera looks, a unit vector.
fn direction(pitch: f32, heading: f32) -> Vector3 {
    Vector3::new(-heading.sin() * pitch.cos(), heading.cos() * pitch.cos(), pitch.sin())
}

/// How far `p` is from the line `a`->`b`, and how far along it (m).
fn beside(a: Vector3, b: Vector3, p: Vector3) -> (f32, f32) {
    let (d, w) = ([b.x - a.x, b.y - a.y, b.z - a.z], [p.x - a.x, p.y - a.y, p.z - a.z]);
    let len2 = d.iter().map(|x| x * x).sum::<f32>();
    let t = if len2 > 0.0 { (d.iter().zip(w).map(|(x, y)| x * y).sum::<f32>() / len2).clamp(0.0, 1.0) } else { 0.0 };
    let off = d.iter().zip(w).map(|(x, y)| (y - x * t).powi(2)).sum::<f32>().sqrt();
    (off, t * len2.sqrt())
}

/// The places within `width` of the line `from`->`to`, nearest along it
/// first: their positions in `places`.
fn on_line(from: Vector3, to: Vector3, width: f32, places: &[Vector3]) -> Vec<usize> {
    let mut near: Vec<(f32, usize)> = places
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let (off, along) = beside(from, to, *p);
            (off <= width).then_some((along, i))
        })
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    near.into_iter().map(|(_, i)| i).collect()
}

/// What `scene.object_at` found: the entry's place in the owner's list (from
/// 0) and the entry.
pub struct Found {
    pub index: usize,
    pub want: Want,
}

/// `owner`'s made object nearest along the camera's line within `reach`,
/// whose place is within `width` of it and that our player can see.
pub fn object_at(m: &Mod, owner: &str, reach: f32, width: f32) -> Option<Found> {
    let me = game::player_ped(m)?;
    let from = m.call(n::GET_FINAL_RENDERED_CAM_COORD, &Args::new())?.vector();
    let rot = m.call(n::GET_FINAL_RENDERED_CAM_ROT, &Args::new().int(2))?.vector();
    if ![from.x, from.y, from.z, rot.x, rot.z].iter().all(|v| v.is_finite()) {
        return None;
    }
    let dir = direction(rot.x, rot.z);
    let to = Vector3::new(from.x + dir.x * reach, from.y + dir.y * reach, from.z + dir.z * reach);
    let made: Vec<(usize, Guid, Want)> = {
        let guard = state();
        let list = guard.as_ref()?.by_owner.get(owner)?;
        list.iter()
            .enumerate()
            .filter_map(|(i, p)| match p.stage {
                Stage::Here(g) => Some((i, g, p.want)),
                _ => None,
            })
            .collect()
    };
    let places: Vec<Vector3> = made.iter().map(|(_, _, w)| spot(w)).collect();
    on_line(from, to, width, &places).into_iter().take(PICK_CHECKS).map(|i| made[i]).find_map(|(index, g, want)| {
        let sees = m.call(n::HAS_ENTITY_CLEAR_LOS_TO_ENTITY, &Args::new().guid(me).guid(g).int(17).int(0))?.bool();
        sees.then_some(Found { index, want })
    })
}

/// What a placed person wears (`scene.peds`' `look`, as `player_look` gives
/// it): kept here once, by a key the person's [`crate::race_organizers::Want`]
/// carries.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Look {
    pub model: u64,
    pub items: Vec<u32>,
    pub variants: Vec<(u32, u32)>,
}

const MOST_LOOKS: usize = 128;
const MOST_ITEMS: usize = 64;

static LOOKS: Mutex<Vec<(u64, std::sync::Arc<Look>)>> = Mutex::new(Vec::new());

fn hex32(v: Value, what: &str) -> mlua::Result<u32> {
    match v {
        Value::String(s) => {
            let s = s.to_str()?;
            u32::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|_| mlua::Error::runtime(format!("scene.peds: {what} {s} is not hex")))
        }
        _ => Err(mlua::Error::runtime(format!("scene.peds: {what} is a hex string"))),
    }
}

/// `{model?, items = {"hex", ...}, variants = {{"hex", "hex"}, ...}}`: kept,
/// and its key. `model` falls back to `fallback`.
pub fn look(t: &Table, fallback: Option<u64>) -> mlua::Result<(u64, u64)> {
    let model = match t.get::<Value>("model")? {
        Value::String(s) => {
            let s = s.to_str()?;
            u64::from_str_radix(s.trim_start_matches("0x"), 16).ok().filter(|v| *v != 0)
                .ok_or_else(|| mlua::Error::runtime(format!("scene.peds: look model {s} is not a hex hash")))?
        }
        Value::Nil => fallback.ok_or_else(|| mlua::Error::runtime("scene.peds: a look needs a model"))?,
        _ => return Err(mlua::Error::runtime("scene.peds: a look's model is a hex string")),
    };
    let mut items = Vec::new();
    if let Some(list) = t.get::<Option<Table>>("items")? {
        for v in list.sequence_values::<Value>() {
            if items.len() < MOST_ITEMS {
                items.push(hex32(v?, "item")?);
            }
        }
    }
    let mut variants = Vec::new();
    if let Some(list) = t.get::<Option<Table>>("variants")? {
        for pair in list.sequence_values::<Table>() {
            let pair = pair?;
            if variants.len() < MOST_ITEMS {
                variants.push((hex32(pair.get::<Value>(1)?, "variant")?, hex32(pair.get::<Value>(2)?, "variant")?));
            }
        }
    }
    let look = Look { model, items, variants };
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    look.hash(&mut h);
    let key = h.finish();
    let mut all = LOOKS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(at) = all.iter().position(|(k, _)| *k == key) {
        let kept = all.remove(at);
        all.push(kept);
    } else {
        if all.len() >= MOST_LOOKS {
            all.remove(0);
        }
        all.push((key, std::sync::Arc::new(look)));
    }
    Ok((model, key))
}

pub fn look_of(key: u64) -> Option<std::sync::Arc<Look>> {
    LOOKS.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(k, _)| *k == key).map(|(_, l)| l.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lua_list(code: &str) -> mlua::Result<Vec<Want>> {
        let lua = mlua::Lua::new();
        let t: Table = lua.load(code).eval()?;
        parse(&t)
    }

    #[test]
    fn an_entry_takes_pitch_roll_and_switches() {
        let w = lua_list(r#"{{x=1, y=2, z=3, heading=-90, pitch=10, roll=370, model="0xab", collision=false, frozen=false, id=7}}"#).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!((w[0].heading, w[0].pitch, w[0].roll), (270.0, 10.0, 10.0));
        assert_eq!((w[0].collision, w[0].frozen, w[0].id, w[0].model), (false, false, Some(7), 0xab));
        let d = lua_list(r#"{{x=1, y=2, z=3, model="ab"}}"#).unwrap();
        assert_eq!((d[0].pitch, d[0].roll, d[0].collision, d[0].frozen, d[0].id), (0.0, 0.0, true, true, None));
    }

    #[test]
    fn bad_entries_are_refused() {
        assert!(lua_list(r#"{{x=1, y=2, z=3, model="ab", collision="no"}}"#).is_err());
        assert!(lua_list(r#"{{x=1, y=2, z=3, model="ab", id=1.5}}"#).is_err());
        assert!(lua_list(r#"{{x=1, y=2, z=3, model="ab", id=2}, {x=1, y=2, z=3, model="ab", id=2}}"#).is_err());
        assert!(lua_list(r#"{{x=1, y=2, z=3, model="ab", pitch=0/0}}"#).is_err());
    }

    #[test]
    fn the_limit_is_per_list() {
        let ok = format!("local t = {{}} for i = 1, {MOST} do t[i] = {{x=i, y=0, z=0, model='ab'}} end return t");
        assert_eq!(lua_list(&ok).unwrap().len(), MOST);
        let over = format!("local t = {{}} for i = 1, {} do t[i] = {{x=i, y=0, z=0, model='ab'}} end return t", MOST + 1);
        assert!(lua_list(&over).is_err());
    }

    fn want(x: f32, id: Option<i64>) -> Want {
        Want { at: [x, 0.0, 0.0], heading: 0.0, pitch: 0.0, roll: 0.0, model: 1, collision: true, frozen: true, id }
    }

    #[test]
    fn an_id_keeps_a_made_object_through_a_move() {
        let g = Guid::default();
        let mut old = vec![Some(Placed { want: want(1.0, Some(5)), stage: Stage::Here(g), moved: false })];
        let p = take(&mut old, &want(2.0, Some(5))).expect("kept by its id");
        assert!(p.moved && p.want.at[0] == 2.0 && p.stage == Stage::Here(g));
        assert!(old[0].is_none());
        // Without an id, or not made yet, a moved entry is a new object.
        let mut old = vec![Some(Placed { want: want(1.0, None), stage: Stage::Here(g), moved: false })];
        assert!(take(&mut old, &want(2.0, None)).is_none());
        let mut old = vec![Some(Placed { want: want(1.0, Some(5)), stage: Stage::Find(Instant::now()), moved: false })];
        assert!(take(&mut old, &want(2.0, Some(5))).is_none());
        // The same entry is kept as it is.
        let mut old = vec![Some(Placed { want: want(1.0, None), stage: Stage::Away, moved: false })];
        assert!(take(&mut old, &want(1.0, None)).is_some_and(|p| !p.moved));
    }

    #[test]
    fn checks_go_round_the_made_objects_in_turn() {
        assert_eq!(turn(0, 0), (0, 0, 0));
        assert_eq!(turn(0, 10), (0, 10, 0));
        let (first, n, next) = turn(0, 100);
        assert_eq!((first, n, next), (0, CHECKS, CHECKS));
        let (first, n, next) = turn(90, 100);
        assert_eq!((first, n, next), (90, CHECKS, (90 + CHECKS) % 100));
        assert!(in_turn(95, 90, n, 100) && in_turn(5, 90, n, 100) && !in_turn(50, 90, n, 100));
        // Fewer made than before: start again from the first.
        assert_eq!(turn(40, 20).0, 0);
    }

    #[test]
    fn the_line_finds_the_nearest_object_beside_it() {
        let (a, b) = (Vector3::new(0.0, 0.0, 0.0), Vector3::new(0.0, 20.0, 0.0));
        let places = [Vector3::new(0.5, 10.0, 0.0), Vector3::new(0.2, 4.0, 0.0), Vector3::new(3.0, 2.0, 0.0), Vector3::new(0.0, 25.0, 0.0)];
        assert_eq!(on_line(a, b, 1.0, &places), vec![1, 0]);
        assert_eq!(on_line(a, b, 0.3, &places), vec![1]);
        let d = direction(0.0, std::f32::consts::FRAC_PI_2);
        assert!((d.x + 1.0).abs() < 1e-6 && d.y.abs() < 1e-6);
    }

    #[test]
    fn reach_and_width_stay_in_range() {
        assert_eq!(parse_range(None, REACH, 1.0, REACH_MAX, "reach"), Ok(REACH));
        assert_eq!(parse_range(Some(5.0), REACH, 1.0, REACH_MAX, "reach"), Ok(5.0));
        assert!(parse_range(Some(0.5), REACH, 1.0, REACH_MAX, "reach").is_err());
        assert!(parse_range(Some(f64::NAN), WIDTH, 0.1, WIDTH_MAX, "width").is_err());
        assert!(parse_range(Some(6.0), WIDTH, 0.1, WIDTH_MAX, "width").is_err());
    }
}
