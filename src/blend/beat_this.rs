//! Optional Windows worker. No decoded audio or predictions are saved.
use super::{Beat, SURE, Sketch, Voice};
use crate::rate::Rate;
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const HZ: usize = 22050;
const SAMPLES: usize = 12 * HZ;
const FRAMES: usize = 12 * 50;
/// How often the voice is told of in a clip, and the samples between.
const VOICE: usize = 512;
const HOP: usize = 512;
static BUSY: Mutex<()> = Mutex::new(());

pub(super) fn worker() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let dir = std::env::current_exe().ok()?.parent()?.join("beat-this");
    ["beat-this.exe", "onnxruntime.dll", "logmel.ort", "beat_this_small0.ort", "vocals.ort"]
        .iter()
        .all(|file| dir.join(file).is_file())
        .then(|| dir.join("beat-this.exe"))
}

pub(super) struct Audio {
    rate: Rate,
    temp: Vec<f32>,
    pcm: Vec<u8>,
}

impl Audio {
    pub(super) fn new(rate: u32, seconds: f64) -> Self {
        Self {
            rate: Rate::new(rate, HZ as u32),
            temp: vec![],
            pcm: Vec::with_capacity(2 * HZ * seconds.ceil() as usize),
        }
    }

    pub(super) fn add(&mut self, frames: &[f32]) {
        self.temp.clear();
        self.rate.turn(frames, &mut self.temp);
        for &[a, b] in self.temp.as_chunks::<2>().0 {
            self.pcm.extend_from_slice(&(((a + b) * 16384.) as i16).to_le_bytes());
        }
    }

    /// The 12 seconds from `at` on, or the last there are, and which second they begin at.
    fn clip(&self, at: f64) -> Option<(&[u8], f64)> {
        let latest = (self.pcm.len() / 2).checked_sub(SAMPLES)?;
        let first = ((at.max(0.) * HZ as f64) as usize).min(latest);
        Some((&self.pcm[first * 2..(first + SAMPLES) * 2], first as f64 / HZ as f64))
    }
}

/// Listens to an end: for who sings until its last sound, and for the beat where it is still loud.
pub(super) fn end(s: &mut Sketch, audio: &Audio, cancel: &AtomicBool) -> Option<()> {
    let (beats, from) = audio.clip(s.over() - 12.)?;
    let (_, last) = audio.clip(s.end() - 12.)?;
    let long = (VOICE * HOP) as f64 / HZ as f64;
    let clips = 1 + ((last / long) as usize).min(3);
    let at = last - (clips - 1) as f64 * long;
    let voices = (0..clips).map(|k| Some(audio.clip(at + k as f64 * long)?.0)).collect::<Option<Vec<_>>>()?;
    let told = ask(&voices, &[beats], cancel)?;
    let (sung, scores) = told.split_at(clips * VOICE);
    (s.voice, s.grid) = (Some(voice(sung, at)), grid(scores, from));
    Some(())
}

pub(super) fn start(s: &mut Sketch, audio: &Audio, cancel: &AtomicBool) -> Option<()> {
    let (clip, at) = audio.clip(s.begun())?;
    let told = ask(&[clip], &[clip], cancel)?;
    s.voice = Some(voice(&told[..VOICE], at));
    s.grid = grid(&told[VOICE..], at);
    Some(())
}

fn voice(told: &[u8], at: f64) -> Voice {
    Voice { at, step: HOP as f64 / HZ as f64, sung: told.iter().map(|v| *v > 0).collect() }
}

/// What the worker tells of these clips, one after the other.
fn ask(voices: &[&[u8]], beats: &[&[u8]], cancel: &AtomicBool) -> Option<Vec<u8>> {
    let _guard = BUSY.try_lock().ok()?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let exe = worker()?;
    let mut cmd = Command::new(&exe);
    cmd.args([voices.len().to_string(), beats.len().to_string()]);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let mut child = cmd.current_dir(exe.parent()?).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().ok()?;
    let mut input = child.stdin.take()?;
    let started = Instant::now();
    let clips = [voices, beats].concat().concat();
    let result = std::thread::Builder::new().name("beat-input".into()).spawn(move || input.write_all(&clips));
    // The complete reply fits in the pipe. Never hold up playback for a late prediction.
    let success = loop {
        if result.is_err() || cancel.load(Ordering::Relaxed) || started.elapsed() > Duration::from_secs(10) {
            break false;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break false,
        }
    };
    if !success {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    result.ok()?.join().ok()?.ok()?;
    let mut told = vec![0; voices.len() * VOICE + beats.len() * FRAMES * 2];
    child.stdout.take()?.read_exact(&mut told).ok()?;
    Some(told)
}

// Fit one steady pulse. In real songs the model skips beats, adds some and falls to half the tempo for a while, so the
// pulse must explain most of what it found, not all of it. What fits worse is left to the signal tracker.
fn grid(scores: &[u8], offset: f64) -> Option<(Beat, Option<Beat>)> {
    let frames = scores.as_chunks::<2>().0;
    let peaks: Vec<_> = frames
        .iter()
        .enumerate()
        .filter(|&(i, p)| {
            p[0] >= 90
                && frames[i.saturating_sub(4)..i].iter().all(|v| v[0] < p[0])
                && frames[i + 1..(i + 5).min(frames.len())].iter().all(|v| v[0] <= p[0])
        })
        .map(|(i, _)| i as f64)
        .collect();
    let (from, to) = (*peaks.first()?, *peaks.last()?);
    if peaks.len() < 8 {
        return None;
    }
    // The beats of a pulse through one peak, numbered from there, and how far each is from where it should be.
    let hits = |period: f64, anchor: f64| {
        peaks.iter().filter_map(move |&k| {
            let n = ((k - anchor) / period).round();
            let off = (k - anchor - n * period).abs();
            (off < 2.5).then_some((n, k, off))
        })
    };
    let mut best = (0., 0., 0.);
    for period in (150..=500).map(|p| p as f64 / 10.) {
        let beats = ((to - from) / period).round() + 1.;
        for &anchor in &peaks {
            let (count, off) = hits(period, anchor).fold((0., 0.), |(n, sum), (.., off)| (n + 1., sum + off));
            // Both a beat without a peak and a peak off the beat count against it.
            let fit = 2. * count / (beats + peaks.len() as f64);
            let score = fit - 0.02 * off / count;
            if fit >= 0.7 && score > best.0 {
                best = (score, period, anchor);
            }
        }
    }
    let (score, period, anchor) = best;
    let found: Vec<_> = hits(period, anchor).map(|(n, k, _)| (n, k)).collect();
    if score == 0. || found.len() < 8 || found.last()?.1 - found[0].1 < FRAMES as f64 / 2. {
        return None;
    }
    let n = found.len() as f64;
    let center = found.iter().map(|f| f.0).sum::<f64>() / n;
    let avg = found.iter().map(|f| f.1).sum::<f64>() / n;
    let slope = found.iter().map(|(i, k)| (i - center) * (k - avg)).sum::<f64>()
        / found.iter().map(|(i, _)| (i - center).powi(2)).sum::<f64>();
    let first = avg - center * slope;
    let beat = Beat { period: slope / 50., first: offset + first / 50., sure: SURE };
    let mut strength = [0.; 4];
    let mut counts = [0usize; 4];
    for (i, k) in found {
        let (i, k) = ((i as i64).rem_euclid(4) as usize, k as usize);
        let peak = frames[k.saturating_sub(2)..(k + 3).min(frames.len())].iter().map(|p| p[1]).max()?;
        strength[i] += peak as f64;
        counts[i] += 1;
    }
    for (value, count) in strength.iter_mut().zip(counts) {
        *value /= count.max(1) as f64;
    }
    let mut order = [0, 1, 2, 3];
    order.sort_by(|&a, &b| strength[b].total_cmp(&strength[a]));
    let top = order[0];
    let bar = (counts[top] >= 3 && strength[top] >= 128. && strength[top] - strength[order[1]] >= 35.)
        .then_some(Beat { period: beat.period * 4., first: beat.first + beat.period * top as f64, ..beat });
    Some((beat, bar))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reliable_grid_with_pickup_and_uncertain_meter() {
        let mut frames = [0; FRAMES * 2];
        assert!(grid(&frames, 1.).is_none());
        for i in 0..24 {
            frames[2 * (10 + 25 * i)] = 220;
        }
        let near = |b: Beat, period: f64, at: f64| {
            assert!((b.period - period).abs() < 0.01 && (b.after(at - period / 2.) - at).abs() < 0.03, "{b:?}");
        };
        let (beat, bar) = grid(&frames, 1.).unwrap();
        near(beat, 0.5, 1.2);
        assert!(bar.is_none());
        for i in (2..24).step_by(4) {
            frames[2 * (10 + 25 * i) + 1] = 255
        }
        near(grid(&frames, 1.).unwrap().1.unwrap(), 2., 2.2);
        // Half the tempo for four seconds, and a beat that is not there.
        for i in [9, 11, 13, 15] {
            frames[2 * (10 + 25 * i)] = 0;
        }
        frames[2 * (10 + 25 * 5 + 8)] = 255;
        let (beat, bar) = grid(&frames, 1.).unwrap();
        near(beat, 0.5, 1.2);
        near(bar.unwrap(), 2., 2.2);
    }

    #[test]
    fn no_grid_without_a_steady_pulse() {
        let mut seed = 1u32;
        for _ in 0..50 {
            let (mut frames, mut at) = ([0; FRAMES * 2], 0);
            while at < FRAMES {
                frames[2 * at] = 220;
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                at += 10 + (seed >> 16) as usize % 40;
            }
            assert!(grid(&frames, 0.).is_none());
        }
        // A tempo that drifts from 120 to 80.
        let (mut frames, mut at) = ([0; FRAMES * 2], 0.);
        while at < FRAMES as f64 {
            frames[2 * at as usize] = 220;
            at += 25. + at / 48.;
        }
        assert!(grid(&frames, 0.).is_none());
        // A pulse that stops after four seconds.
        let mut frames = [0; FRAMES * 2];
        for i in 0..10 {
            frames[2 * 20 * i] = 220;
        }
        assert!(grid(&frames, 0.).is_none());
    }
}
