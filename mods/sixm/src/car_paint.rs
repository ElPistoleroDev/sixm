//! `car.paint(car, {primary=, secondary=, tertiary=, trim=})`: fits catalog
//! paint items to one of our own shared cars, and the F9 `paintitems` probe
//! that lists which paint items this game's catalog holds.
//!
//! GTA 6 has no numbered colours: a car's paint is the item fitted in each of
//! its four paint slots. This uses only what is already proven for paint
//! (`docs/vehicle-paint-sync.md`, `vehicle_paint.rs`, `vehicle_looks.rs`):
//! the fitted-item writer `_ADD_MOD_ITEM_TO_VEHICLE`, only when its entry
//! bytes match (`paint_factory::writer_supported`); every item checked to sit
//! in that slot in this title's own catalog and to resolve to a catalog paint;
//! and only on a car that reads back stopped and empty. Our car's looks then
//! reach other players as any fitted part does (`vehicle_looks`).

use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod};
use larp_net::{
    View, VEHICLE_LOOKS_SLOT_PAINT_PRIMARY, VEHICLE_LOOKS_SLOT_PAINT_SECONDARY,
    VEHICLE_LOOKS_SLOT_PAINT_TERTIARY, VEHICLE_LOOKS_SLOT_PAINT_TRIM,
};

const SLOT_ITEM: u64 = 0x5F92584040AFFA8B;
const CATALOG_PAINT: u64 = 0xCC9674C536710C5C;
const APPLY: u64 = 0xF8D9720AB9633C40;

/// The four paint slots by the names a script uses.
pub const SLOTS: [(&str, u32); 4] = [
    ("primary", VEHICLE_LOOKS_SLOT_PAINT_PRIMARY),
    ("secondary", VEHICLE_LOOKS_SLOT_PAINT_SECONDARY),
    ("tertiary", VEHICLE_LOOKS_SLOT_PAINT_TERTIARY),
    ("trim", VEHICLE_LOOKS_SLOT_PAINT_TRIM),
];

/// The most items the probe lists.
const MOST_ITEMS: usize = 4096;

/// Why a car was not painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not connected, no such shared car, or not bound here yet.
    NoCar,
    /// Another player's game holds the car: only the holder may paint it.
    NotYours,
    /// Someone sits in it, or a seat can't be read.
    NotEmpty,
    /// It moves, or its speed can't be read.
    Moving,
    /// This game has no proven paint writer or catalog.
    Unsupported,
    /// An item isn't a paint for that slot in this game's catalog.
    NotAPaint,
    /// A car (an aircraft, a boat) whose parts can't be read.
    NoParts,
}

impl Refused {
    pub fn why(self) -> &'static str {
        match self {
            Self::NoCar => "no car",
            Self::NotYours => "not yours",
            Self::NotEmpty => "not empty",
            Self::Moving => "moving",
            Self::Unsupported => "not supported",
            Self::NotAPaint => "not a paint",
            Self::NoParts => "no parts",
        }
    }
}

/// A paint item as a script gives it: a whole number, or 1-8 hex digits
/// (`0x` allowed) as `paintitems` writes them.
pub fn parse_item(text: Option<&str>, number: Option<f64>) -> Option<u32> {
    let item = match (text, number) {
        (Some(t), _) => {
            let d = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
            if !(1..=8).contains(&d.len()) || !d.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(d, 16).ok()?
        }
        (None, Some(v)) if v.fract() == 0.0 && (1.0..u32::MAX as f64).contains(&v) => v as u32,
        _ => return None,
    };
    (item != 0 && item != u32::MAX).then_some(item)
}

/// The slot hash for a slot's name.
pub fn slot_named(name: &str) -> Option<u32> {
    SLOTS.iter().find(|(n, _)| *n == name).map(|(_, s)| *s)
}

fn supported(m: &Mod) -> bool {
    crate::paint_factory::writer_supported()
        && [APPLY, CATALOG_PAINT, SLOT_ITEM].into_iter().all(|id| m.native_exists(id))
}

/// Checked as the remote-looks path checks an item before it is written.
fn is_paint_for(m: &Mod, item: u32, slot: u32) -> bool {
    crate::paint_factory::catalog_slot(item) == Some(slot)
        && crate::vehicle_paint::catalog_rgb(m, item).is_some()
}

fn empty_and_still(m: &Mod, car: Guid) -> Result<(), Refused> {
    let speed = m.call(n::GET_ENTITY_SPEED, &Args::new().guid(car)).map(|r| r.float());
    if !speed.is_some_and(|v| (0.0..0.15).contains(&v)) {
        return Err(Refused::Moving);
    }
    let count = m
        .call(n::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS, &Args::new().guid(car))
        .map(|r| r.int())
        .and_then(crate::world::capped_passengers)
        .ok_or(Refused::NotEmpty)?;
    if (-1..count).all(|seat| crate::world::seat_occupant(m, car, seat) == Some(None)) {
        Ok(())
    } else {
        Err(Refused::NotEmpty)
    }
}

/// Fits each `(slot, item)` to shared car `obj`, which our game must hold.
/// The number of items sent to the writer (0 when the car already has them
/// all). The writer returns nothing: `F9 paint @<car>` reads back the result.
pub fn paint(m: &Mod, view: Option<&View>, obj: u32, wants: &[(u32, u32)]) -> Result<usize, Refused> {
    let view = view.ok_or(Refused::NoCar)?;
    let (car, model) = crate::objects::paint_vehicle(view, obj).ok_or(Refused::NoCar)?;
    let owner = view.objects.get(&obj).map(|o| o.owner);
    if view.id.is_none() || owner != view.id {
        return Err(Refused::NotYours);
    }
    if !supported(m) {
        return Err(Refused::Unsupported);
    }
    if crate::world::existence(m, car) != Some(true) || crate::world::model_of(m, car) != Some(model) {
        return Err(Refused::NoCar);
    }
    if !crate::paint_factory::inspect_mod_comp(car).is_some_and(|s| s.road_or_bike && s.comp != 0) {
        return Err(Refused::NoParts);
    }
    if wants.iter().any(|&(slot, item)| !is_paint_for(m, item, slot)) {
        return Err(Refused::NotAPaint);
    }
    empty_and_still(m, car)?;
    let mut sent = 0;
    for &(slot, item) in wants {
        let now = m.call(SLOT_ITEM, &Args::new().guid(car).uint(slot)).map(|r| r.uint());
        if now == Some(item) {
            continue;
        }
        if m.call(APPLY, &Args::new().guid(car).uint(item)).is_some() {
            sent += 1;
        }
    }
    m.log(&format!("ev=car_paint object={obj} model={model:016x} items={} sent={sent}", wants.len()));
    Ok(sent)
}

/// F9 `paintitems`: writes every paint item of this game's catalog, with its
/// slot and catalog colour, to `paint-items.tsv` in SixM's data folder, and
/// says how many each slot has. Read-only: nothing is fitted.
pub fn probe(m: &Mod) -> Result<String, String> {
    if !crate::paint_factory::catalog_supported() || !m.native_exists(CATALOG_PAINT) {
        return Err("This game has no catalog reader SixM knows.".into());
    }
    let slots = SLOTS.map(|(_, s)| s);
    let items = crate::paint_factory::catalog_items(&slots, MOST_ITEMS)
        .ok_or("The catalog couldn't be read.")?;
    let mut text = String::from("item\tslot\tr\tg\tb\n");
    let mut counts = [0usize; 4];
    for (item, slot) in items {
        let Some([r, g, b]) = crate::vehicle_paint::catalog_rgb(m, item) else { continue };
        let Some(i) = slots.iter().position(|s| *s == slot) else { continue };
        counts[i] += 1;
        text.push_str(&format!("{item:08x}\t{}\t{r}\t{g}\t{b}\n", SLOTS[i].0));
    }
    let file = m.data_dir().join("paint-items.tsv");
    std::fs::create_dir_all(m.data_dir()).and_then(|_| std::fs::write(&file, text)).map_err(|e| e.to_string())?;
    Ok(format!(
        "Paint items: primary {}, secondary {}, tertiary {}, trim {}; written to paint-items.tsv in SixM's data folder.",
        counts[0], counts[1], counts[2], counts[3]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_whole_numbers_or_hex() {
        assert_eq!(parse_item(Some("0x1a2b"), None), Some(0x1a2b));
        assert_eq!(parse_item(Some("c10c80aa"), None), Some(0xc10c80aa));
        assert_eq!(parse_item(None, Some(42.0)), Some(42));
        for bad in ["", "0x", "0", "ffffffff", "123456789", "xyz"] {
            assert_eq!(parse_item(Some(bad), None), None, "{bad}");
        }
        assert_eq!(parse_item(None, Some(1.5)), None);
        assert_eq!(parse_item(None, Some(0.0)), None);
        assert_eq!(parse_item(None, Some(-3.0)), None);
    }

    #[test]
    fn slots_go_by_name() {
        assert_eq!(slot_named("primary"), Some(VEHICLE_LOOKS_SLOT_PAINT_PRIMARY));
        assert_eq!(slot_named("trim"), Some(VEHICLE_LOOKS_SLOT_PAINT_TRIM));
        assert_eq!(slot_named("accent"), None);
    }
}
