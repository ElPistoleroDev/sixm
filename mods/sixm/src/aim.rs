//! `world.aim([reach])`: what is in the middle of the screen, for client
//! scripts (a developer pointing at a car or a person), and F9's `rayprobe`.
//!
//! Nobody has checked this game's shape tests yet, so `world.aim` does not
//! use them: like the compatibility layer's rays (`fivem`), it looks along
//! the camera's line for the nearest vehicle or ped beside it that our player
//! can see. It hits no buildings, ground or props: this build's object pool
//! is not known either. `rayprobe` calls the real shape test once, on the
//! same line, and logs what came back, so it can be checked in the game.

use larp_mod_api::{Args, Guid, Mod, Vector3, game, natives as n};

/// How far `world.aim` looks when not told (m), and at most.
pub const REACH: f32 = 100.0;
pub const REACH_MAX: f32 = 1000.0;
/// How far beside the line a car's or a ped's middle may be (m).
const CAR_WIDTH: f32 = 2.0;
const PED_WIDTH: f32 = 0.6;
/// Candidates nearest along the line checked for sight, at most.
const LOOKS: usize = 8;

/// What `world.aim` found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub at: Vector3,
    pub vehicle: bool,
    pub model: Option<u64>,
    /// The shared car's object id, when it is one.
    pub object: Option<u32>,
    /// The player's id, when the ped is another player's.
    pub player: Option<u32>,
}

/// The camera's place and the way it looks (a unit vector).
pub fn camera(m: &Mod) -> Option<(Vector3, Vector3)> {
    let from = m.call(n::GET_FINAL_RENDERED_CAM_COORD, &Args::new())?.vector();
    let rot = m.call(n::GET_FINAL_RENDERED_CAM_ROT, &Args::new().int(2))?.vector();
    let ok = |v: Vector3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
    (ok(from) && ok(rot)).then(|| (from, direction(rot.x, rot.z)))
}

/// Rotations are radians in this build (x pitch, z heading; see
/// `world::aim_state`).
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

/// The reach a call asks for: [`REACH`] when left out, else 1 to [`REACH_MAX`].
pub fn parse_reach(reach: Option<f64>) -> Result<f32, String> {
    match reach {
        None => Ok(REACH),
        Some(r) if r.is_finite() && (1.0..=f64::from(REACH_MAX)).contains(&r) => Ok(r as f32),
        Some(_) => Err("world.aim: reach is 1 to 1000 m".into()),
    }
}

fn coords(m: &Mod, e: Guid) -> Option<Vector3> {
    m.call(n::GET_ENTITY_COORDS, &Args::new().guid(e).bool(true)).map(|r| r.vector())
        .filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite())
}

fn sees(m: &Mod, a: Guid, b: Guid) -> bool {
    m.call(n::HAS_ENTITY_CLEAR_LOS_TO_ENTITY, &Args::new().guid(a).guid(b).int(17).int(0)).is_some_and(|r| r.bool())
}

/// The nearest vehicle or ped on the camera's line within `reach`, that our
/// player sees. Our own ped and the car we sit in are looked through.
pub fn aim(m: &Mod, reach: f32) -> Option<Hit> {
    let me = game::player_ped(m)?;
    let ours = crate::world::vehicle_of(m, me);
    let (from, dir) = camera(m)?;
    let to = Vector3::new(from.x + dir.x * reach, from.y + dir.y * reach, from.z + dir.z * reach);
    let cars = crate::pool::vehicles().unwrap_or_default().into_iter().map(|e| (e, true));
    let peds = crate::pool::peds().unwrap_or_default().into_iter().map(|e| (e, false));
    let mut near: Vec<(f32, Guid, bool, Vector3)> = cars
        .chain(peds)
        .filter(|(e, _)| *e != me && Some(*e) != ours)
        .filter_map(|(e, vehicle)| {
            let at = coords(m, e)?;
            let (off, along) = beside(from, to, at);
            (off <= if vehicle { CAR_WIDTH } else { PED_WIDTH }).then_some((along, e, vehicle, at))
        })
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (_, e, vehicle, at) = near.into_iter().take(LOOKS).find(|(_, e, _, _)| sees(m, me, *e))?;
    Some(Hit {
        at,
        vehicle,
        model: crate::world::model_of(m, e),
        object: if vehicle { crate::objects::object_id_for_vehicle(e) } else { None },
        player: if vehicle { None } else { crate::puppets::plate_guids().into_iter().find(|(_, p)| *p == e).map(|(id, _)| id) },
    })
}

/// F9's `rayprobe [reach]`: one real `START_EXPENSIVE_SYNCHRONOUS_SHAPE_TEST_LOS_PROBE`
/// along the camera's line (everything, our ped left out), its result read
/// at once with `GET_SHAPE_TEST_RESULT` into roomy buffers, and every slot
/// written out as it came, next to what `world.aim` finds. Not checked in the
/// game: neither native is known to be safe to call here, and their slots
/// are guessed from the native list; the probe is only run by someone who
/// types it.
pub fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    let reach = match args.first() {
        Some(a) => a.parse::<f64>().ok().map(Some).map(parse_reach).and_then(Result::ok).ok_or("rayprobe [1-1000]")?,
        None => REACH,
    };
    if !m.native_exists(n::START_EXPENSIVE_SYNCHRONOUS_SHAPE_TEST_LOS_PROBE) || !m.native_exists(n::GET_SHAPE_TEST_RESULT) {
        return Err("rayprobe: no shape test natives in this build".into());
    }
    let me = game::player_ped(m).ok_or("rayprobe: no player yet")?;
    let (from, dir) = camera(m).ok_or("rayprobe: the camera can't be read here")?;
    let to = Vector3::new(from.x + dir.x * reach, from.y + dir.y * reach, from.z + dir.z * reach);
    let start = Args::new().vector(from).vector(to).int(-1).guid(me).int(7);
    let handle = m.call(n::START_EXPENSIVE_SYNCHRONOUS_SHAPE_TEST_LOS_PROBE, &start).ok_or("rayprobe: the start call gave nothing")?;
    let (mut hit, mut end, mut normal, mut entity) = ([0u64; 4], [0u64; 4], [0u64; 4], [0u64; 4]);
    let result = m.call(
        n::GET_SHAPE_TEST_RESULT,
        &Args::new().int(handle.int()).ptr(hit.as_mut_ptr()).ptr(end.as_mut_ptr()).ptr(normal.as_mut_ptr()).ptr(entity.as_mut_ptr()).bool(false),
    );
    let floats = |b: &[u64; 4]| {
        let f = |i: usize| f32::from_bits((b[i / 2] >> (32 * (i % 2))) as u32);
        format!("{:.2},{:.2},{:.2} | {:.2},{:.2},{:.2}", f(0), f(1), f(2), f(0), f(2), f(4))
    };
    let slots = |b: &[u64; 4]| b.iter().map(|s| format!("{s:016x}")).collect::<Vec<_>>().join(" ");
    let found = aim(m, reach).map_or("nothing".to_owned(), |h| format!("{} at {:.2},{:.2},{:.2}", if h.vehicle { "vehicle" } else { "ped" }, h.at.x, h.at.y, h.at.z));
    let text = format!(
        "rayprobe: from {:.2},{:.2},{:.2} to {:.2},{:.2},{:.2}; handle {:016x}; result {}; hit [{}]; end [{}] as floats {}; normal [{}]; entity [{}]; world.aim: {found}",
        from.x, from.y, from.z, to.x, to.y, to.z,
        handle.0[0],
        result.map_or("none".to_owned(), |r| format!("{:016x}", r.0[0])),
        slots(&hit), slots(&end), floats(&end), slots(&normal), slots(&entity),
    );
    m.log(&text);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_camera_looks_north_at_heading_zero_and_west_at_a_quarter_turn() {
        let d = direction(0.0, 0.0);
        assert!(d.x.abs() < 1e-6 && (d.y - 1.0).abs() < 1e-6 && d.z.abs() < 1e-6);
        let d = direction(0.0, std::f32::consts::FRAC_PI_2);
        assert!((d.x + 1.0).abs() < 1e-6 && d.y.abs() < 1e-6);
        let d = direction(std::f32::consts::FRAC_PI_2, 0.0);
        assert!((d.z - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_point_is_measured_beside_and_along_the_line() {
        let (a, b) = (Vector3::new(0.0, 0.0, 0.0), Vector3::new(0.0, 10.0, 0.0));
        assert_eq!(beside(a, b, Vector3::new(3.0, 4.0, 0.0)), (3.0, 4.0));
        assert_eq!(beside(a, b, Vector3::new(0.0, 13.0, 4.0)), (5.0, 10.0));
    }

    #[test]
    fn the_reach_defaults_and_stays_in_range() {
        assert_eq!(parse_reach(None), Ok(REACH));
        assert_eq!(parse_reach(Some(5.0)), Ok(5.0));
        assert!(parse_reach(Some(0.5)).is_err());
        assert!(parse_reach(Some(f64::NAN)).is_err());
        assert!(parse_reach(Some(1001.0)).is_err());
    }
}
