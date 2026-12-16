//! `scene.objects(list)`: objects a resource places in the world, made by
//! each game for itself (nothing is sent between players: the server gives
//! every player's script the same list). Each one stands at its place, facing
//! its heading, held still, while the player is near; it goes when the player
//! is far, when the list drops it, and when the resource stops.
//!
//! Made the way held items are ([`crate::held`]): CREATE_OBJECT never says
//! what it made, so what is found at that very place with that model and
//! belongs to us is the one. Not checked in the game yet for objects standing
//! in the world rather than in a hand.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, Vector3, game, natives as n};
use mlua::{Table, Value};

/// Objects per resource.
pub const MOST: usize = 128;
/// Made within this far of the player (m), and taken away beyond `FAR`.
const NEAR: f32 = 150.0;
const FAR: f32 = 200.0;
const LOADS_WITHIN: Duration = Duration::from_secs(10);
const FOUND_WITHIN: Duration = Duration::from_secs(5);
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// One request to the game per tick.
const APART_IN_TIME: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Want {
    pub at: [f32; 3],
    /// Degrees, 0 north, counter-clockwise.
    pub heading: f32,
    pub model: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Away,
    Load(Instant),
    Find(Instant),
    Here(Guid),
    Failed(Instant),
}

struct Placed {
    want: Want,
    stage: Stage,
}

#[derive(Default)]
struct State {
    by_owner: BTreeMap<String, Vec<Placed>>,
    /// Ours that are no longer wanted: asked to go until they are gone.
    leaving: Vec<(Guid, u64)>,
    last_ask: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `{ {x=, y=, z=, heading=?, model="hex"}, ... }`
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
        let at = [num("x")?, num("y")?, num("z")?];
        let heading = match t.get::<Value>("heading")? {
            Value::Nil => 0.0,
            _ => num("heading")?,
        };
        if !at.iter().chain([&heading]).all(|v| v.is_finite() && v.abs() < 100_000.0) {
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
        if out.len() >= MOST {
            return Err(mlua::Error::runtime("scene.objects: at most 128"));
        }
        out.push(Want { at, heading: heading.rem_euclid(360.0), model });
    }
    Ok(out)
}

/// `owner`'s objects are now `want` (empty: none). Those still asked for stay.
pub fn set(owner: &str, want: Vec<Want>) {
    let mut guard = state();
    let s = guard.get_or_insert_with(State::default);
    let old = s.by_owner.remove(owner).unwrap_or_default();
    let mut old: Vec<Option<Placed>> = old.into_iter().map(Some).collect();
    let mut list = Vec::new();
    for w in want {
        let kept = old.iter_mut().find(|p| p.as_ref().is_some_and(|p| p.want == w)).and_then(Option::take);
        list.push(kept.unwrap_or(Placed { want: w, stage: Stage::Away }));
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

fn hold(m: &Mod, g: Guid, w: &Want) {
    let _ = crate::world::set_heading(m, g, w.heading);
    let _ = m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(g).bool(true));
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
    let mut leaving = Vec::new();
    for list in s.by_owner.values_mut() {
        for p in list.iter_mut() {
            let at = spot(&p.want);
            let far = at.distance(me);
            p.stage = match p.stage {
                Stage::Here(g) if far > FAR => {
                    leaving.push((g, p.want.model));
                    Stage::Away
                }
                Stage::Here(g) => match ours(m, g, p.want.model) {
                    Some(false) => Stage::Away,
                    _ => Stage::Here(g),
                },
                Stage::Failed(since) if now.duration_since(since) >= RETRY_AFTER => Stage::Away,
                Stage::Away if far <= NEAR && may_ask => Stage::Load(now),
                Stage::Load(since) => {
                    if now.duration_since(since) > LOADS_WITHIN {
                        Stage::Failed(now)
                    } else if !may_ask || !crate::world::load_model(m, p.want.model) {
                        Stage::Load(since)
                    } else if !matches!(at_spot(m, at, p.want.model), Some(None)) {
                        // Something with that model is there already: wait.
                        Stage::Load(since)
                    } else {
                        may_ask = false;
                        s.last_ask = Some(now);
                        if create(m, at, p.want.model) { Stage::Find(now) } else { Stage::Failed(now) }
                    }
                }
                Stage::Find(since) => match at_spot(m, at, p.want.model) {
                    Some(Some(g)) if ours(m, g, p.want.model) == Some(true) => {
                        hold(m, g, &p.want);
                        Stage::Here(g)
                    }
                    _ if now.duration_since(since) > FOUND_WITHIN => Stage::Failed(now),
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
    format!("scene objects: {} asked, {here} here, {failed} failed, {} leaving", all.len(), s.leaving.len())
}
