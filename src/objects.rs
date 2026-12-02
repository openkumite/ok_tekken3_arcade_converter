//! What the game's glb of a stage has besides the still model: the parts the game never draws left out, the
//! torches' flame, the carousel and the helicopter. All from routines of TET2/VER.E1:
//!
//! - **Cells never drawn** (0x801D73E4 returns at once for them): three of the first stage's and three of the
//!   sixth's.
//! - **The flame** (the seventh and the thirteenth stage; `stage::FLAME_FRAMES`): the faces whose texture the game
//!   copies the flame's pictures over.
//! - **The carousel** (the fourth stage; placed by 0x801E59FC, turned by 0x801E5AD0): the half platform with its
//!   horses turns by 5/4096 of a turn each frame, and after 136 frames, a sixth of a turn, the game sets it back
//!   (`period`: the model is the near half alone and repeats every sixth); two half roof rings and four banners
//!   stand still.
//!   The game draws the far cells (from 0xD2 on) behind it and the banners before everything.
//! - **The helicopter** (the twelfth stage): neither drawn (0x801E2A68) nor moved (0x801E3D0C) until the round is
//!   over (0x801E2A2C: round state 6, the K.O.). From then on it sways (yaw, height and roll, 0x801E40C0) with its
//!   rotor turning by 0x29F/4096 of a turn a frame, and after 121 frames (0x801E3F68) goes one of the game's four
//!   ways (gp+0xB94, the frame counter's low bits when the stage is set up, 0x801E3DE0): 0 hovers on, 1-3 fly
//!   round the ring and below it (0x801E4A0C, 0x801E4E04, 0x801E54B4). [`flights`] runs the game's own routines
//!   for each way. The game draws the body and the main rotor on it (0x801E2C64); the tail rotor's model is never
//!   drawn.
//!
//! Angles are the PlayStation's (4096 a turn; its Y axis is down): about Y they turn the other way in the glb.

use crate::mips::Cpu;
use crate::model::{Face, parse_model, parse_stage};
use crate::roms::{EXE_BASE, Files, Stage, lz_decompress};
use crate::stage::{Built, build};
use crate::tim::Vram;
use crate::{SCALE, u32_at};
use anyhow::{Context, Result, bail};
use std::f64::consts::TAU;

/// A turn about the line through `pivot` (metres, the model's space) along `axis`, `rate` radians a frame.
pub struct Spin {
    pub pivot: [f64; 3],
    pub axis: [f64; 3],
    pub rate: f64,
    /// after this many frames it is back where it began (None: it turns on)
    pub period: Option<u32>,
}

/// Meshes drawn together, in the order the game draws them: far first.
pub struct Layer {
    pub built: Built,
    pub spin: Option<Spin>,
}

const DROPPED: [(usize, [usize; 3]); 2] = [(0, [0xC6, 0xC7, 0xD8]), (5, [0x53, 0x63, 0x6B])];
/// Where in VRAM the flame's pictures are copied to.
const FLAME_AT: [(usize, [i32; 2]); 2] = [(6, [16, 896]), (12, [16, 960])];
const CAROUSEL_STAGE: usize = 3;
/// The carousel's platform is set back after this many frames: only its near half is a model.
const CAROUSEL_FRAMES: u32 = 136;
const CAROUSEL_BACK_CELLS: usize = 0xD2;
const HELICOPTER_STAGE: usize = 11;
/// The helicopter's frames after the K.O. in the glb: a minute, more than a round's end takes.
pub const FLIGHT_FRAMES: usize = 3600;
/// The main rotor's place on the body (0x801E3DE0: part 1's), in the body's axes.
pub const ROTOR_AT: [i32; 3] = [0, -300, 0];

pub type M3 = [[f64; 3]; 3];
const ONE: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn angle(units: i32) -> f64 {
    f64::from(units) * TAU / 4096.0
}
fn about_y(a: f64) -> M3 {
    let (s, c) = a.sin_cos();
    [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
}
fn about_z(a: f64) -> M3 {
    let (s, c) = a.sin_cos();
    [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
}
fn about_x(a: f64) -> M3 {
    let (s, c) = a.sin_cos();
    [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
}
fn turn(m: &M3, p: [f64; 3]) -> [f64; 3] {
    m.map(|r| r[0] * p[0] + r[1] * p[1] + r[2] * p[2])
}
fn times(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
/// A point of the stage model's space (the PlayStation's axes) in the glb's metres.
pub fn point(x: i32, y: i32, z: i32) -> [f64; 3] {
    [f64::from(x) * SCALE, f64::from(-y) * SCALE, f64::from(-z) * SCALE]
}

/// The game's turn of an object (RotMatrix, 0x801F0034: Ry Rx Rz) in the glb's axes (Y and Z the other way).
pub fn turned(t: [i16; 3]) -> M3 {
    let m = times(&times(&about_y(angle(t[1].into())), &about_x(angle(t[0].into()))), &about_z(angle(t[2].into())));
    let flip = [1.0, -1.0, -1.0];
    std::array::from_fn(|i| std::array::from_fn(|j| m[i][j] * flip[i] * flip[j]))
}

/// A turn as glTF's quaternion (x, y, z, w).
pub fn quaternion(m: &M3) -> [f64; 4] {
    let t = m[0][0] + m[1][1] + m[2][2];
    if t > 0.0 {
        let s = (t + 1.0).sqrt() * 2.0;
        [(m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, s / 4.0]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [s / 4.0, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s, (m[2][1] - m[1][2]) / s]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [(m[0][1] + m[1][0]) / s, s / 4.0, (m[1][2] + m[2][1]) / s, (m[0][2] - m[2][0]) / s]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [(m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, s / 4.0, (m[1][0] - m[0][1]) / s]
    }
}

/// The helicopter's body and main rotor in their own axes, if the stage has it.
pub fn helicopter(stage: usize, files: &Files) -> Result<Option<[Built; 2]>> {
    let Some(h) = files.helicopter.as_ref().filter(|_| stage == HELICOPTER_STAGE) else { return Ok(None) };
    Ok(Some([object(h, 1, [0.0; 3], &ONE, [0.0; 3])?, object(h, 2, [0.0; 3], &ONE, [0.0; 3])?]))
}

/// The helicopter each frame after the K.O.: its place (the game's units), its turn and its rotor's turn about the
/// rotor's axis (4096 a turn).
pub struct Flight {
    pub at: Vec<[i16; 3]>,
    pub turn: Vec<[i16; 3]>,
    pub rotor: Vec<i16>,
}

/// The game's four ways after the K.O., [`FLIGHT_FRAMES`] each, by the game's own routines run on the program
/// `exe`, found by what they do rather than at one version's addresses: the set-up (0x801E3DE0: turn x -0x9F stored
/// through `lui at`, then yaw 0x71C; the height -0x190; the way, `andi v0, v0, 3`, stored through gp) and the step
/// (0x801E3D0C: `slti 0x79`, 121 frames of sway alone, then the way's routine 0x801E3F68 before the sway
/// 0x801E40C0 each frame).
pub fn flights(exe: &[u8]) -> Result<Vec<Flight>> {
    // (the routines' own state is at gp+0xB4C..; any free memory does)
    const GP: u32 = 0x8038_0000;
    let words: Vec<u32> = exe.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    let addr = |i: usize| EXE_BASE.wrapping_add(4 * i as u32);
    // (an address stored through `lui at, hi` and `sh v0, lo(at)`)
    let stored = |lui: u32, sh: u32| (lui << 16).wrapping_add(sh & 0xFFFF).wrapping_sub((sh & 0x8000) << 1);
    let setup = (words.windows(4))
        .position(|w| w[0] == 0x2402_FF61 && w[1] >> 16 == 0x3C01 && w[2] >> 16 == 0xA422 && w[3] == 0x3402_071C)
        .context("no set-up of the helicopter in the program")?;
    let turn = stored(words[setup + 1], words[setup + 2]);
    let body = words.get(setup..setup + 0x60).context("the helicopter's set-up")?;
    let y = body.iter().position(|w| *w == 0x2402_FE70).context("the helicopter's height")?;
    let k = (y..body.len() - 1)
        .find(|&k| body[k] >> 16 == 0x3C01 && body[k + 1] >> 16 == 0xA422)
        .context("the helicopter's place")?;
    let at = stored(body[k], body[k + 1]).wrapping_sub(2);
    let way = body.windows(2).find(|w| w[0] == 0x3042_0003 && w[1] >> 16 == 0xA782).context("the helicopter's way")?[1]
        & 0xFFFF;
    let jal =
        |i: usize| words.get(i).filter(|w| *w >> 26 == 3).map(|w| (addr(i) & 0xF000_0000) | (w & 0x03FF_FFFF) << 2);
    // (`lh v0, count(gp)`, then `slti v0, v0, 0x79` and the two calls)
    let (go, sway) = (3..words.len())
        .find_map(|i| {
            (words[i] == 0x2842_0079 && words[i - 3] >> 16 == 0x8782)
                .then(|| Some((jal(i + 3)?, jal(i + 8)?)))
                .flatten()
        })
        .context("no step of the helicopter in the program")?;
    let mut cpu = Cpu::new();
    cpu.map(EXE_BASE, exe);
    let read = |cpu: &mut Cpu, a: u32| [0, 1, 2].map(|k| cpu.read(a + 2 * k, 2) as u16 as i16);
    let mut ways = Vec::new();
    for w in 0..4 {
        cpu.r[28] = GP;
        cpu.call(addr(setup), &[])?;
        if read(&mut cpu, turn) != [-0x9F, 0x71C, 0] || read(&mut cpu, at) != [0, -0x190, 0x1068] {
            bail!("the helicopter's set-up does not place it");
        }
        cpu.write(GP.wrapping_add(way), 2, w)?;
        let mut f = Flight { at: Vec::new(), turn: Vec::new(), rotor: Vec::new() };
        for n in 0..FLIGHT_FRAMES {
            if n >= 0x79 {
                cpu.call(go, &[])?;
            }
            cpu.call(sway, &[])?;
            f.at.push(read(&mut cpu, at));
            f.turn.push(read(&mut cpu, turn));
            // (part 1's turn, about y)
            f.rotor.push(read(&mut cpu, turn + 8)[1]);
        }
        ways.push(f);
    }
    Ok(ways)
}

/// Model `model` of an object's files (the first: its textures), moved by `local`, turned by `rot`, moved by `at`.
fn object(files: &[Vec<u8>], model: usize, local: [f64; 3], rot: &M3, at: [f64; 3]) -> Result<Built> {
    let (tims, model) =
        (files.first().context("an object's textures")?, files.get(model).context("an object's model")?);
    let mut vram = Vram::default();
    // (packed as the program is, if it is not a TIM: as a stage's texture files)
    match u32_at(tims, 0, "an object's textures")? {
        0x10 => vram.load_tims(tims)?,
        _ => vram.load_tims(&lz_decompress(tims, 0)?)?,
    }
    let (verts, faces) = parse_model(model, true)?;
    let mut built = build(vram, &verts, &faces, None)?;
    for (_, g) in &mut built.groups {
        for p in &mut g.pos {
            *p = add(turn(rot, add(*p, local)), at);
        }
    }
    Ok(built)
}

/// Stage `stage`'s layers for the game's glb, far first.
pub fn layers(stage: usize, st: &Stage, files: &Files) -> Result<Vec<Layer>> {
    let mut vram = Vram::default();
    for t in &st.tims {
        vram.load_tims(t)?;
    }
    let flame = FLAME_AT.iter().find(|f| f.0 == stage).map(|f| f.1).filter(|_| files.flames.is_some());
    if let (Some(_), Some(f)) = (flame, &files.flames) {
        vram.load_tims(f)?;
    }
    let (verts, mut faces) = parse_stage(&st.model)?;
    if let Some((_, cells)) = DROPPED.iter().find(|d| d.0 == stage) {
        faces.retain(|f| !cells.contains(&f.cell));
    }
    let still = |built| Layer { built, spin: None };
    let model = |faces: &[Face]| Ok::<_, anyhow::Error>(still(build(vram.clone(), &verts, faces, flame)?));
    match (stage, &files.carousel) {
        (CAROUSEL_STAGE, Some(c)) => {
            let at = point(0, -300, 3100);
            let (back, front): (Vec<Face>, Vec<Face>) = faces.into_iter().partition(|f| f.cell >= CAROUSEL_BACK_CELLS);
            let half = about_y(-angle(0x800));
            Ok(vec![
                model(&back)?,
                Layer {
                    built: object(c, 1, [0.0; 3], &about_y(-angle(0x955)), at)?,
                    spin: Some(Spin {
                        pivot: at,
                        axis: [0.0, 1.0, 0.0],
                        rate: angle(5),
                        period: Some(CAROUSEL_FRAMES),
                    }),
                },
                still(object(c, 2, [0.0; 3], &ONE, at)?),
                still(object(c, 3, [0.0; 3], &half, at)?),
                model(&front)?,
                still(object(c, 4, [0.0; 3], &half, [0.0; 3])?),
            ])
        }
        _ => Ok(vec![model(&faces)?]),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn turns() {
        // a quarter turn about Y takes +Z to +X; about X, +Y to +Z; the PlayStation's point has Y and Z the other way
        let near = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-12);
        assert!(near(turn(&about_y(angle(1024)), [0.0, 0.0, 1.0]), [1.0, 0.0, 0.0]));
        assert!(near(turn(&about_x(angle(1024)), [0.0, 1.0, 0.0]), [0.0, 0.0, 1.0]));
        assert!(near(turn(&times(&about_y(angle(1024)), &about_x(angle(1024))), [0.0, 1.0, 0.0]), [1.0, 0.0, 0.0]));
        assert_eq!(point(1000, -300, 3100), [1.0, 0.3, -3.1]);
        // the game's yaw of a quarter turn is the glb's other way
        let h = std::f64::consts::FRAC_1_SQRT_2;
        let q = |a: [f64; 4], b: [f64; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-12);
        assert!(q(quaternion(&turned([0, 1024, 0])), [0.0, -h, 0.0, h]));
        // its turns go Ry Rx Rz: TET2/VER.E1's RotMatrix (0x801F0034) of (300, 700, 1100), run by `mips`, 4096 = 1
        // (its sines are a table's)
        let game = [1359, -2119, 3222, 3641, -427, -1819, 1276, 3473, 1743];
        let m = turned([300, 700, 1100]);
        let flip = [1.0, -1.0, -1.0];
        assert!(
            (0..9).all(|k| (m[k / 3][k % 3] * flip[k / 3] * flip[k % 3] * 4096.0 - f64::from(game[k])).abs() < 8.0)
        );
    }
}
