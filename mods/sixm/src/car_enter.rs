//! `car.enter(car, seat?)`: our player put straight into a seat of a shared
//! car that is here, as the game's own `SET_PED_INTO_VEHICLE` does it (no
//! walk to the door, no animation). The driver's seat of someone else's car
//! is then asked for as when they climb in themselves (see `objects`).

use larp_mod_api::{Mod, game};
use larp_net::View;

/// Why a seat was not given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not connected, no such shared car, or not bound here yet.
    NoCar,
    /// No player yet, or the player is dead.
    NoPlayer,
    /// Someone else sits in that seat, or another player drives the car.
    Taken,
    /// A move, a race or the game's own guard holds seating for now.
    Busy,
    /// The player is falling, or the car is wrecked.
    NotNow,
}

impl Refused {
    pub fn why(self) -> &'static str {
        match self {
            Self::NoCar => "no car",
            Self::NoPlayer => "no player",
            Self::Taken => "taken",
            Self::Busy => "busy",
            Self::NotNow => "not now",
        }
    }
}

/// The seat a call names: the driver's (-1) when left out, else -1 to 15.
pub fn parse_seat(seat: Option<i64>) -> Result<i32, String> {
    match seat {
        None => Ok(-1),
        Some(s) if (-1..=15).contains(&s) => Ok(s as i32),
        Some(_) => Err("car.enter: seat is -1 (driver) to 15".into()),
    }
}

/// Seats our player in `seat` of shared car `obj`.
pub fn enter(m: &Mod, view: Option<&View>, obj: u32, seat: i32) -> Result<(), Refused> {
    let view = view.ok_or(Refused::NoCar)?;
    let (car, _) = crate::objects::paint_vehicle(view, obj).ok_or(Refused::NoCar)?;
    let me = game::player_ped(m).ok_or(Refused::NoPlayer)?;
    if crate::world::is_dead(m, me) {
        return Err(Refused::NoPlayer);
    }
    if crate::world::vehicle_of(m, me) == Some(car) && crate::world::seat_of(m, me, car) == Some(seat as i8) {
        return Ok(());
    }
    let sitting = crate::world::seat_occupant(m, car, seat).flatten();
    let driven = seat == -1 && crate::ride::is_remotely_driven(m, view, car, Some(obj));
    allowed(sitting.is_some_and(|p| p != me) || driven, crate::tp::seat_waits() || crate::race::current_lock().is_some())?;
    match crate::world::try_put_in(m, me, car, seat) {
        Some(true) => Ok(()),
        Some(false) => Err(Refused::NotNow),
        None => Err(Refused::Busy),
    }
}

fn allowed(taken: bool, busy: bool) -> Result<(), Refused> {
    if busy {
        Err(Refused::Busy)
    } else if taken {
        Err(Refused::Taken)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seat_defaults_to_the_drivers_and_stays_in_range() {
        assert_eq!(parse_seat(None), Ok(-1));
        assert_eq!(parse_seat(Some(2)), Ok(2));
        assert!(parse_seat(Some(-2)).is_err());
        assert!(parse_seat(Some(16)).is_err());
    }

    #[test]
    fn a_move_or_race_comes_before_a_taken_seat() {
        assert_eq!(allowed(true, true), Err(Refused::Busy));
        assert_eq!(allowed(true, false), Err(Refused::Taken));
        assert_eq!(allowed(false, false), Ok(()));
    }
}
