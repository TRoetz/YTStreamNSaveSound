//! Backpressured f32 sample buffer between producer threads and the audio
//! output callback.
//!
//! The producer (ffmpeg reader / capture thread) calls [`Pump::push`], which
//! blocks once the buffer exceeds its capacity so decoding is paced to
//! realtime and memory stays bounded. The cpal output callback calls the
//! `drain_into_*` methods, which never block.

use crate::wavio::{f32_to_i16, f32_to_i32, f32_to_u16};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct Pump {
    q: Mutex<VecDeque<f32>>,
    cap: usize,
    stop: AtomicBool,
}

impl Pump {
    /// ~2 seconds of stereo 48 kHz headroom.
    pub fn new() -> Self {
        Self::with_capacity(48_000 * 2 * 2)
    }

    pub fn with_capacity(cap_samples: usize) -> Self {
        Self {
            q: Mutex::new(VecDeque::new()),
            cap: cap_samples.max(1),
            stop: AtomicBool::new(false),
        }
    }

    /// Blocking push with polling backpressure. Returns `false` if a stop was
    /// requested before the whole chunk was enqueued.
    pub fn push(&self, samples: &[f32]) -> bool {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        while q.len() + samples.len() > self.cap && !self.stopped() {
            drop(q);
            std::thread::sleep(Duration::from_millis(5));
            q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        }
        if self.stopped() {
            return false;
        }
        for &s in samples {
            if q.len() >= self.cap {
                break;
            }
            q.push_back(s);
        }
        true
    }

    /// Non-blocking push used from audio callbacks: drops samples that do not
    /// fit rather than stalling the realtime thread. Returns samples enqueued.
    pub fn try_push(&self, samples: &[f32]) -> usize {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = 0;
        for &s in samples {
            if q.len() >= self.cap {
                break;
            }
            q.push_back(s);
            n += 1;
        }
        n
    }

    pub fn drain_into_f32(&self, out: &mut [f32]) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        for slot in out.iter_mut() {
            *slot = q.pop_front().unwrap_or(0.0);
        }
    }

    pub fn drain_into_i16(&self, out: &mut [i16]) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        for slot in out.iter_mut() {
            *slot = match q.pop_front() {
                Some(s) => f32_to_i16(s),
                None => 0,
            };
        }
    }

    pub fn drain_into_u16(&self, out: &mut [u16]) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        for slot in out.iter_mut() {
            *slot = match q.pop_front() {
                Some(s) => f32_to_u16(s),
                None => 32768,
            };
        }
    }

    pub fn drain_into_i32(&self, out: &mut [i32]) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        for slot in out.iter_mut() {
            *slot = match q.pop_front() {
                Some(s) => f32_to_i32(s),
                None => 0,
            };
        }
    }

    pub fn len_samples(&self) -> usize {
        self.q.lock().map(|q| q.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len_samples() == 0
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

impl Default for Pump {
    fn default() -> Self {
        Self::new()
    }
}