//! `camera.fixed(x, y, z, pitch, heading, fov?)`: the view holds still at a
//! place, looking one way, as a server's login screen over the city needs,
//! until the resource lets go (`camera.fixed()`), or stops.
//!
//! It is a script camera of the title's `DEFAULT_SCRIPTED_CAMERA` kind, made
//! and handed back as the watch camera does ([`crate::watch_cam`]). The sky
//! camera and a watch win: while either is up, this camera is handed back
//! and made again once they are done. The game builds the world around our
//! own character, not around the camera: a resource that shows a place far
//! away moves its player near it too.

use std::sync::{Mutex, MutexGuard, PoisonError};

use larp_mod_api::{Mod, script::camera};

use crate::script_markers::joaat;
use crate::sky_cam::{Shot, apply, with_ready};

/// Degrees, when the resource gives none.
pub const DEFAULT_FOV: f32 = 50.0;

/// Where the camera is and where it looks, as a resource asked for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub pos: [f32; 3],
    /// Degrees: up is positive.
    pub pitch: f32,
    /// Degrees: 0 north, counter-clockwise.
    pub heading: f32,
    pub fov: f32,
}

impl Spot {
    fn shot(&self) -> Shot {
        Shot {
            pos: self.pos,
            pitch: self.pitch.to_radians(),
            heading: self.heading.to_radians(),
        }
    }
}

/// Checks a resource's numbers: each place within 100000 of the origin,
/// pitch -89 to 89, heading -360 to 360, fov 10 to 120.
pub fn spot(
    x: f32,
    y: f32,
    z: f32,
    pitch: f32,
    heading: f32,
    fov: Option<f32>,
) -> Result<Spot, &'static str> {
    let fov = fov.unwrap_or(DEFAULT_FOV);
    if [x, y, z].iter().any(|c| !c.is_finite() || c.abs() >= 100_000.0) {
        return Err("camera.fixed: x, y and z within 100000 of the origin");
    }
    if !pitch.is_finite() || pitch.abs() > 89.0 {
        return Err("camera.fixed: pitch -89 to 89");
    }
    if !heading.is_finite() || heading.abs() > 360.0 {
        return Err("camera.fixed: heading -360 to 360");
    }
    if !fov.is_finite() || !(10.0..=120.0).contains(&fov) {
        return Err("camera.fixed: fov 10 to 120");
    }
    Ok(Spot { pos: [x, y, z], pitch, heading, fov })
}

struct Fixed {
    owner: String,
    spot: Spot,
    /// The camera while it shows the spot.
    cam: Option<i32>,
    /// The spot changed: put the camera there at the next tick.
    moved: bool,
}

static FIXED: Mutex<Option<Fixed>> = Mutex::new(None);

fn fixed() -> MutexGuard<'static, Option<Fixed>> {
    FIXED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A camera let go of outside a tick: handed back at the next one.
static ENDED: Mutex<Option<i32>> = Mutex::new(None);

fn ended() -> MutexGuard<'static, Option<i32>> {
    ENDED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `owner` asks for the view at `spot`, or (None) lets go. Another resource's
/// spot is replaced; letting go of one it doesn't own does nothing.
pub fn ask(owner: &str, spot: Option<Spot>) {
    let mut f = fixed();
    match spot {
        Some(spot) => match f.as_mut() {
            Some(f) => {
                f.owner = owner.to_owned();
                f.moved = f.moved || f.spot != spot;
                f.spot = spot;
            }
            None => {
                *f = Some(Fixed { owner: owner.to_owned(), spot, cam: None, moved: false });
            }
        },
        None => {
            if f.as_ref().is_some_and(|f| f.owner == owner) {
                if let Some(cam) = f.as_ref().and_then(|f| f.cam) {
                    *ended() = Some(cam);
                }
                *f = None;
            }
        }
    }
}

/// What `owner` asked for goes (it stopped, or its start failed). The camera
/// is handed back at the next tick.
pub fn release(owner: &str) {
    ask(owner, None);
}

fn hand_back(m: &Mod, cam: i32) {
    with_ready(|| {
        let _ = camera::render_script_cams(m, false, false, 0, true, false, 0);
        let _ = camera::destroy_cam(m, cam, false);
    });
}

/// Back to the game's camera at once and the spot gone; for sixm unloading
/// too.
pub fn stop(m: &Mod) {
    let f = fixed().take();
    if let Some(cam) = f.and_then(|f| f.cam) {
        hand_back(m, cam);
    }
    if let Some(cam) = ended().take() {
        hand_back(m, cam);
    }
}

pub fn tick(m: &Mod) {
    if let Some(cam) = ended().take() {
        hand_back(m, cam);
    }
    let mut guard = fixed();
    let Some(f) = guard.as_mut() else { return };
    // Not now: the camera is handed back and the spot kept.
    let paused = crate::sky_cam::busy()
        || crate::watch_cam::watched().is_some()
        || crate::story::active(m)
        || !crate::net::joined()
        || !crate::sky_cam::ready_known();
    if paused {
        if let Some(cam) = f.cam.take() {
            hand_back(m, cam);
        }
        return;
    }
    match f.cam {
        Some(cam) => {
            if f.moved {
                let _ = with_ready(|| camera::set_cam_fov(m, cam, f.spot.fov));
                apply(m, cam, f.spot.shot());
                f.moved = false;
            }
        }
        None => {
            let kind = joaat("DEFAULT_SCRIPTED_CAMERA") as i32;
            let made = with_ready(|| camera::create_camera(m, kind, true))
                .flatten()
                .unwrap_or(-1);
            if made == -1 || made == 0 {
                return;
            }
            with_ready(|| {
                let _ = camera::set_cam_fov(m, made, f.spot.fov);
                let _ = camera::set_cam_active(m, made, true);
            });
            apply(m, made, f.spot.shot());
            // No ease: the view is there at once.
            with_ready(|| camera::render_script_cams(m, true, false, 0, true, false, 0));
            f.cam = Some(made);
            f.moved = false;
            m.log(&format!(
                "fixed camera: on at {:.1}, {:.1}, {:.1} for {}",
                f.spot.pos[0], f.spot.pos[1], f.spot.pos[2], f.owner
            ));
        }
    }
}

/// What the player sees now, in degrees: `(x, y, z, pitch, heading, fov)`.
pub fn view(m: &Mod) -> Option<(f32, f32, f32, f32, f32, Option<f32>)> {
    let v = crate::sky_cam::view(m)?;
    let fov = camera::get_final_rendered_cam_fov(m).filter(|f| f.is_finite());
    Some((v.pos[0], v.pos[1], v.pos[2], v.pitch.to_degrees(), v.heading.to_degrees(), fov))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spot_takes_good_numbers_and_defaults_fov() {
        let s = spot(1.0, 2.0, 300.0, -15.0, 270.0, None).unwrap();
        assert_eq!(s.pos, [1.0, 2.0, 300.0]);
        assert_eq!(s.fov, DEFAULT_FOV);
        assert_eq!(spot(0.0, 0.0, 0.0, 0.0, 0.0, Some(70.0)).unwrap().fov, 70.0);
    }

    #[test]
    fn spot_refuses_bad_numbers() {
        assert!(spot(f32::NAN, 0.0, 0.0, 0.0, 0.0, None).is_err());
        assert!(spot(100_000.0, 0.0, 0.0, 0.0, 0.0, None).is_err());
        assert!(spot(0.0, 0.0, 0.0, 90.0, 0.0, None).is_err());
        assert!(spot(0.0, 0.0, 0.0, 0.0, 361.0, None).is_err());
        assert!(spot(0.0, 0.0, 0.0, 0.0, 0.0, Some(5.0)).is_err());
    }

    #[test]
    fn shot_is_in_radians() {
        let s = spot(0.0, 0.0, 0.0, 10.0, 180.0, None).unwrap().shot();
        assert!((s.heading - std::f32::consts::PI).abs() < 1e-5);
    }

    #[test]
    fn letting_go_of_another_owners_spot_does_nothing() {
        let s = spot(0.0, 0.0, 10.0, 0.0, 0.0, None).unwrap();
        ask("a", Some(s));
        release("b");
        assert!(fixed().is_some());
        release("a");
        assert!(fixed().is_none());
    }
}
