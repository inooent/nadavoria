//! Optional Windows worker. No decoded audio or predictions are saved.
use super::{Beat, SURE, Sketch};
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
static BUSY: Mutex<()> = Mutex::new(());

pub(super) fn worker() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let dir = std::env::current_exe().ok()?.parent()?.join("beat-this");
    ["beat-this.exe", "onnxruntime.dll", "logmel.ort", "beat_this_small0.ort"]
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

    fn window(mut self, at: f64) -> Option<(Vec<u8>, f64)> {
        let latest = (self.pcm.len() / 2).checked_sub(SAMPLES)?;
        let first = ((at * HZ as f64) as usize).min(latest);
        self.pcm.copy_within(first * 2..(first + SAMPLES) * 2, 0);
        self.pcm.truncate(2 * SAMPLES);
        Some((self.pcm, first as f64 / HZ as f64))
    }
}

pub(super) fn apply(
    end: &mut Sketch,
    start: &mut Sketch,
    audio: Audio,
    next: Audio,
    cancel: &AtomicBool,
) -> Option<()> {
    let _guard = BUSY.try_lock().ok()?;
    let (a, left) = audio.window(end.over() - 12.)?;
    let (b, right) = next.window(start.begun())?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let exe = worker()?;
    let mut cmd = Command::new(&exe);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let mut child = cmd.current_dir(exe.parent()?).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().ok()?;
    let mut input = child.stdin.take()?;
    let started = Instant::now();
    let result = std::thread::Builder::new().name("beat-input".into()).spawn(move || {
        input.write_all(&a)?;
        input.write_all(&b)
    });
    // The complete reply fits in the pipe. Never hold up playback for a late prediction.
    let success = loop {
        if result.is_err() || cancel.load(Ordering::Relaxed) || started.elapsed() > Duration::from_secs(5) {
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
    let mut scores = [0u8; FRAMES * 4];
    child.stdout.take()?.read_exact(&mut scores).ok()?;
    end.grid = grid(&scores[..FRAMES * 2], left);
    start.grid = grid(&scores[FRAMES * 2..], right);
    crate::log::line(&format!(
        "Beat This! {} ms, confident grids {}/2",
        started.elapsed().as_millis(),
        usize::from(end.grid.is_some()) + usize::from(start.grid.is_some())
    ));
    Some(())
}

// Regress a steady pulse, leaving irregular or weak predictions to the signal tracker.
fn grid(scores: &[u8], offset: f64) -> Option<(Beat, Option<Beat>)> {
    let frames = scores.as_chunks::<2>().0;
    let peaks: Vec<_> = frames
        .iter()
        .enumerate()
        .filter(|&(i, p)| {
            p[0] >= 128
                && frames[i.saturating_sub(4)..i].iter().all(|v| v[0] < p[0])
                && frames[i + 1..(i + 5).min(frames.len())].iter().all(|v| v[0] <= p[0])
        })
        .map(|(i, _)| i)
        .collect();
    if peaks.len() < 8 {
        return None;
    }
    let mut gaps: Vec<_> = peaks.windows(2).map(|p| p[1] - p[0]).collect();
    let middle = gaps.len() / 2;
    let interval = *gaps.select_nth_unstable(middle).1 as f64;
    if !(15.0..=50.).contains(&interval) {
        return None;
    }
    // Allow a missed beat at a chunk boundary without shifting every later downbeat.
    let mut indices = vec![0usize];
    for p in peaks.windows(2) {
        let gap = (p[1] - p[0]) as f64 / interval;
        if !(0.65..=2.35).contains(&gap) {
            return None;
        }
        indices.push(indices.last()? + gap.round() as usize);
    }
    if *indices.last()? + 1 > peaks.len() * 5 / 4 {
        return None;
    }
    let n = peaks.len() as f64;
    let center = indices.iter().sum::<usize>() as f64 / n;
    let avg = peaks.iter().sum::<usize>() as f64 / n;
    let slope = indices.iter().zip(&peaks).map(|(&i, &k)| (i as f64 - center) * (k as f64 - avg)).sum::<f64>()
        / indices.iter().map(|&i| (i as f64 - center).powi(2)).sum::<f64>();
    let first = avg - center * slope;
    if !(15.0..=50.).contains(&slope)
        || indices.iter().zip(&peaks).any(|(&i, &k)| (k as f64 - first - i as f64 * slope).abs() > 2.5)
    {
        return None;
    }
    let beat = Beat { period: slope / 50., first: offset + first / 50., sure: SURE };
    let mut strength = [0.; 4];
    let mut counts = [0usize; 4];
    for (&i, &k) in indices.iter().zip(&peaks) {
        let peak = frames[k.saturating_sub(2)..(k + 3).min(frames.len())].iter().map(|p| p[1]).max()?;
        strength[i % 4] += peak as f64;
        counts[i % 4] += 1;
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
        let (beat, bar) = grid(&frames, 1.).unwrap();
        assert_eq!((beat.period, beat.first), (0.5, 1.2));
        assert!(bar.is_none());
        for i in (2..24).step_by(4) {
            frames[2 * (10 + 25 * i) + 1] = 255
        }
        let bar = grid(&frames, 1.).unwrap().1.unwrap();
        assert_eq!((bar.first, bar.period), (2.2, 2.));
        frames[2 * (10 + 25 * 5)] = 0;
        assert!((grid(&frames, 1.).unwrap().0.period - 0.5).abs() < 1e-9);
        frames[2 * (10 + 25 * 5 + 8)] = 255;
        assert!(grid(&frames, 1.).is_none());
    }
}
