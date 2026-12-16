//! People of the game's own, taken away while the server's `ambient` is off,
//! only after `clearing on` ([`npcs::deletes_games_own`]).
//!
//! The caps ([`crate::npcs`]) only ask the game for no new people. Some come
//! anyway (seen 2026-12-15, a player alone on a server with `ambient = false`),
//! and those there before the world arrived stay. The vehicles have their own
//! sweep ([`crate::race`]); who sat in one it takes goes here too, or they
//! would be left standing in the road.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, Vector3, game, natives as n};

use crate::{npcs, puppets, world};

/// As far as people are taken ([`crate::race::CLEAR_NEAR`], as vehicles), and
/// as many at a time.
const REACH: f32 = crate::race::CLEAR_NEAR;
const MOST: usize = 8;
/// The least time between two log lines, and the most kinds in one.
const SAY_EVERY: Duration = Duration::from_secs(10);
const SAY_KINDS: usize = 5;
/// Kinds left alone are said once each; this many are remembered.
const KNOWN_MOST: usize = 64;

/// What the game says of a person. `None`: it could not be read.
#[derive(Clone, Copy)]
struct Person {
    riding: Option<bool>,
    dead: Option<bool>,
    mission: Option<bool>,
    population: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Take,
    /// Not looked for here: in a vehicle when looking on foot, or the reverse.
    Pass,
    Leave(&'static str),
}

/// Only a person every read agrees on is taken. `seated`: looked for in a
/// vehicle's seats rather than on foot.
fn verdict(p: Person, seated: bool) -> Verdict {
    match p.riding {
        None => return Verdict::Leave("unread"),
        Some(riding) if riding != seated => return Verdict::Pass,
        Some(_) => {}
    }
    match (p.mission, p.dead) {
        (Some(true), _) => Verdict::Leave("mission"),
        // The game takes its own dead away.
        (_, Some(true)) => Verdict::Leave("dead"),
        (Some(false), Some(false)) if crate::race::games_own(p.population) => Verdict::Take,
        (Some(false), Some(false)) => Verdict::Leave("type"),
        _ => Verdict::Leave("unread"),
    }
}

/// A person sixm, a player or the server has a claim on.
fn claimed(g: Guid, player: Guid, model: u64, at: Vector3) -> bool {
    g == player
        || world::delete_asked(g)
        || puppets::is_puppet(g)
        || crate::skin::is_own(g)
        || crate::objects::is_object(g)
        || crate::is_ours(g)
        || npcs::is_shared(g)
        || puppets::pending_player_ped(g, model, at)
}

fn read(m: &Mod, g: Guid) -> Person {
    Person {
        riding: game::in_any_vehicle(m, g),
        dead: m.call(n::IS_PED_DEAD_OR_DYING, &Args::new().guid(g).bool(true)).map(|r| r.bool()),
        mission: m.call(n::IS_ENTITY_A_MISSION_ENTITY, &Args::new().guid(g)).map(|r| r.bool()),
        population: m.call(n::GET_ENTITY_POPULATION_TYPE, &Args::new().guid(g)).map(|r| r.int()),
    }
}

/// Retires `g` if it is the game's own, by the bounded grace every copy gets.
fn consider(m: &Mod, g: Guid, player: Guid, at: Vector3, seated: bool) -> bool {
    if !world::exists(m, g) {
        return false;
    }
    let Some(model) = world::model_of(m, g).filter(|model| *model != 0) else { return false };
    if claimed(g, player, model, at) {
        return false;
    }
    let person = read(m, g);
    match verdict(person, seated) {
        Verdict::Take => {
            npcs::delete_ambient(m, g);
            tally(|t| t.took(model, person.population));
            true
        }
        Verdict::Pass => false,
        Verdict::Leave(why) => {
            tally(|t| t.left(model, person.population, why));
            false
        }
    }
}

/// From the population's look, alone or not: the nearest people on foot go
/// first. Free roam with the screen faded in is the caller's to check.
pub(crate) fn clear_people(m: &Mod, player: Guid, here: Vector3) {
    if !npcs::deletes_games_own() {
        return;
    }
    let mut near: Vec<(f32, Guid, Vector3)> = crate::pool::peds().unwrap_or_default().into_iter()
        .filter_map(|g| game::coords(m, g).map(|c| (c.distance(here), g, c)))
        .filter(|(far, _, _)| *far < REACH)
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut taken = 0;
    for (_, g, at) in near {
        if taken >= MOST {
            break;
        }
        taken += usize::from(consider(m, g, player, at, false));
    }
    if let Some(line) = tally(|t| t.line(Instant::now())) {
        m.log(&line);
        crate::stats::event(line);
    }
}

/// Everyone in a vehicle, or `None` if a seat or their number is unreadable.
fn riders(passengers: Option<i32>, mut seat: impl FnMut(i32) -> Option<Option<Guid>>) -> Option<Vec<Guid>> {
    let count = passengers.and_then(world::capped_passengers)?;
    let mut all = Vec::new();
    for index in -1..count {
        all.extend(seat(index)?);
    }
    Some(all)
}

/// Whether nobody in `car` is a player, another player's copy, the server's
/// or a script's: `None` when a seat, or who sits in it, cannot be read.
pub(crate) fn riders_unclaimed(m: &Mod, car: Guid, player: Guid) -> Option<bool> {
    let passengers = m.call(n::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS, &Args::new().guid(car)).map(|r| r.int());
    for g in riders(passengers, |seat| world::seat_occupant(m, car, seat))? {
        let model = world::model_of(m, g).filter(|model| *model != 0)?;
        let at = game::coords(m, g)?;
        if claimed(g, player, model, at) {
            return Some(false);
        }
    }
    Some(true)
}

/// Before the vehicle sweep takes `car`: the game's own people in it go with
/// it. Anyone else is put beside it, as ever.
pub(crate) fn clear_riders(m: &Mod, car: Guid, player: Guid) {
    if !npcs::deletes_games_own() || !crate::story::free(m) {
        return;
    }
    let passengers = m.call(n::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS, &Args::new().guid(car)).map(|r| r.int());
    for g in riders(passengers, |seat| world::seat_occupant(m, car, seat)).unwrap_or_default() {
        if let Some(at) = game::coords(m, g) {
            consider(m, g, player, at, true);
        }
    }
}

/// What to say of those taken and left: model and population type only.
struct Tally {
    said: Option<Instant>,
    took: BTreeMap<(u64, Option<i32>), u32>,
    left: BTreeSet<(u64, Option<i32>, &'static str)>,
    known: BTreeSet<(u64, Option<i32>, &'static str)>,
}

static TALLY: Mutex<Tally> = Mutex::new(Tally::new());

fn tally<R>(f: impl FnOnce(&mut Tally) -> R) -> R {
    f(&mut TALLY.lock().unwrap_or_else(|e| e.into_inner()))
}

fn type_name(population: Option<i32>) -> String {
    population.map_or("unread".into(), |t| t.to_string())
}

impl Tally {
    const fn new() -> Self {
        Self { said: None, took: BTreeMap::new(), left: BTreeSet::new(), known: BTreeSet::new() }
    }

    fn took(&mut self, model: u64, population: Option<i32>) {
        *self.took.entry((model, population)).or_default() += 1;
    }

    fn left(&mut self, model: u64, population: Option<i32>, why: &'static str) {
        let kind = (model, population, why);
        if self.known.len() < KNOWN_MOST && self.known.insert(kind) {
            self.left.insert(kind);
        }
    }

    /// The server's log takes only letters, digits and `_=. -` in a line.
    fn line(&mut self, now: Instant) -> Option<String> {
        if self.took.is_empty() && self.left.is_empty()
            || self.said.is_some_and(|at| now.saturating_duration_since(at) < SAY_EVERY)
        {
            return None;
        }
        self.said = Some(now);
        let (took, left) = (std::mem::take(&mut self.took), std::mem::take(&mut self.left));
        let mut line = format!("ev=ambient_people cleared={} left_kinds={}", took.values().sum::<u32>(), left.len());
        for ((model, population), count) in took.iter().take(SAY_KINDS) {
            line += &format!(" took={model:x}.{}.{count}", type_name(*population));
        }
        for (model, population, why) in left.iter().take(SAY_KINDS) {
            line += &format!(" left={model:x}.{}.{why}", type_name(*population));
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALKER: Person = Person { riding: Some(false), dead: Some(false), mission: Some(false), population: Some(4) };

    #[test]
    fn the_games_own_people_go_whatever_their_type_is() {
        for t in 1..7 {
            assert_eq!(verdict(Person { population: Some(t), ..WALKER }, false), Verdict::Take, "type {t}");
        }
    }

    #[test]
    fn a_players_a_scripts_and_an_unknown_person_stay() {
        for t in [Some(-1), Some(0), Some(7), Some(8), Some(9), None] {
            assert_eq!(verdict(Person { population: t, ..WALKER }, false), Verdict::Leave("type"), "type {t:?}");
        }
        assert_eq!(verdict(Person { mission: Some(true), ..WALKER }, false), Verdict::Leave("mission"));
        assert_eq!(verdict(Person { dead: Some(true), ..WALKER }, false), Verdict::Leave("dead"));
    }

    #[test]
    fn what_cannot_be_read_is_left() {
        assert_eq!(verdict(Person { mission: None, ..WALKER }, false), Verdict::Leave("unread"));
        assert_eq!(verdict(Person { dead: None, ..WALKER }, false), Verdict::Leave("unread"));
        assert_eq!(verdict(Person { riding: None, ..WALKER }, false), Verdict::Leave("unread"));
        assert_eq!(verdict(Person { riding: None, ..WALKER }, true), Verdict::Leave("unread"));
    }

    #[test]
    fn riders_go_only_with_their_vehicle() {
        let rider = Person { riding: Some(true), ..WALKER };
        assert_eq!(verdict(rider, false), Verdict::Pass);
        assert_eq!(verdict(rider, true), Verdict::Take);
        assert_eq!(verdict(WALKER, true), Verdict::Pass);
        assert_eq!(verdict(Person { population: Some(8), ..rider }, true), Verdict::Leave("type"));
    }

    #[test]
    fn every_seat_is_read_or_nobody_is_taken() {
        let driver = Guid { low: 1, high: 2 };
        let passenger = Guid { low: 3, high: 2 };
        let seat = |s| Some(match s { -1 => Some(driver), 1 => Some(passenger), _ => None });
        assert_eq!(riders(Some(3), seat), Some(vec![driver, passenger]));
        assert_eq!(riders(Some(3), |s| if s == 2 { None } else { seat(s) }), None);
        assert_eq!(riders(None, seat), None);
        assert_eq!(riders(Some(-1), seat), None);
    }

    #[test]
    fn the_log_is_capped_and_says_a_kind_left_once() {
        let t = Instant::now();
        let mut tally = Tally::new();
        assert_eq!(tally.line(t), None);
        tally.took(0xab, Some(4));
        tally.took(0xab, Some(4));
        tally.left(0xcd, Some(8), "type");
        assert_eq!(tally.line(t).as_deref(), Some("ev=ambient_people cleared=2 left_kinds=1 took=ab.4.2 left=cd.8.type"));
        tally.left(0xcd, Some(8), "type");
        assert_eq!(tally.line(t + SAY_EVERY), None, "said already");
        tally.took(0xab, Some(6));
        assert!(tally.line(t + SAY_EVERY / 2).is_none(), "too soon, but not lost");
        assert_eq!(tally.line(t + SAY_EVERY).as_deref(), Some("ev=ambient_people cleared=1 left_kinds=0 took=ab.6.1"));
        for model in 0..200 {
            tally.took(u64::MAX - model, None);
            tally.left(u64::MAX - model, None, "mission");
        }
        let line = tally.line(t + SAY_EVERY * 3).unwrap();
        assert!(tally.known.len() <= KNOWN_MOST);
        assert!(line.len() < 400, "the server drops longer lines: {}", line.len());
        assert!(line.chars().all(|c| c.is_ascii_alphanumeric() || "_=. -".contains(c)));
    }
}
