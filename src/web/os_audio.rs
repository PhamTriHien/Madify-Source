use std::f64::consts::TAU;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

pub const RENDER_QUANTUM: usize = 128;

const DEFAULT_SAMPLE_RATE: f32 = 48_000.0;
const WASAPI_BUFFER_DURATION_HNS: i64 = 200_000;
const WASAPI_WAIT_TIMEOUT_MS: u32 = 100;
const MIN_FFT_SIZE: usize = 32;
const MAX_FFT_SIZE: usize = 32_768;
const DEFAULT_FFT_SIZE: usize = 2048;
const ANALYSER_MIN_DECIBELS: f64 = -100.0;
const ANALYSER_MAX_DECIBELS: f64 = 0.0;

const WAVE_FORMAT_PCM_TAG: u16 = WAVE_FORMAT_PCM as u16;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_PCM: GUID =
    GUID::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioContextState {
    Suspended,
    Running,
    Closed,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OscillatorType {
    Sine,
    Square,
    Sawtooth,
    Triangle,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BiquadFilterType {
    Lowpass,
    Highpass,
    Bandpass,
    Notch,
    Peaking,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AudioNodeId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParamEventKind {
    SetValue,
    LinearRamp,
}

#[derive(Clone, Copy, Debug)]
struct ParamEvent {
    kind: ParamEventKind,
    time: f64,
    value: f32,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct AudioParam {
    pub value: f32,
    events: Vec<ParamEvent>,
}

#[allow(dead_code)]
impl AudioParam {
    pub fn new(value: f32) -> Self {
        Self {
            value,
            events: Vec::new(),
        }
    }

    pub fn set_value_at_time(&mut self, value: f32, start_time: f64) {
        self.insert_event(ParamEvent {
            kind: ParamEventKind::SetValue,
            time: start_time.max(0.0),
            value,
        });
    }

    pub fn linear_ramp_to_value_at_time(&mut self, value: f32, end_time: f64) {
        self.insert_event(ParamEvent {
            kind: ParamEventKind::LinearRamp,
            time: end_time.max(0.0),
            value,
        });
    }

    pub fn sample_at(&self, t: f64) -> f32 {
        if self.events.is_empty() {
            return self.value;
        }
        let mut prev_time = 0.0f64;
        let mut prev_val = self.value;
        for ev in &self.events {
            if t < ev.time {
                return match ev.kind {
                    ParamEventKind::SetValue => prev_val,
                    ParamEventKind::LinearRamp => {
                        if ev.time <= prev_time {
                            ev.value
                        } else if t <= prev_time {
                            prev_val
                        } else {
                            let frac = ((t - prev_time) / (ev.time - prev_time)).clamp(0.0, 1.0);
                            prev_val + (ev.value - prev_val) * frac as f32
                        }
                    }
                };
            }
            prev_time = ev.time;
            prev_val = ev.value;
        }
        prev_val
    }

    fn has_automation(&self) -> bool {
        !self.events.is_empty()
    }

    fn insert_event(&mut self, event: ParamEvent) {
        if !event.time.is_finite() || !event.value.is_finite() {
            return;
        }
        let pos = self
            .events
            .iter()
            .position(|existing| existing.time > event.time)
            .unwrap_or(self.events.len());
        self.events.insert(pos, event);
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum AudioNodeKind {
    Destination,
    Oscillator {
        wave: OscillatorType,
        frequency: AudioParam,
        detune: AudioParam,
        phase: f64,
        start_time: Option<f64>,
        stop_time: Option<f64>,
    },
    Gain {
        gain: AudioParam,
    },
    BiquadFilter {
        kind: BiquadFilterType,
        frequency: AudioParam,
        q: AudioParam,
        gain_db: AudioParam,
        z1_l: f64,
        z2_l: f64,
        z1_r: f64,
        z2_r: f64,
    },
    BufferSource {
        channels: Vec<Vec<f32>>,
        sample_rate: f32,
        looping: bool,
        playback_rate: AudioParam,
        cursor: f64,
        start_time: Option<f64>,
        stop_time: Option<f64>,
    },
    Analyser {
        fft_size: usize,
        ring: Vec<f32>,
        write_pos: usize,
    },
}

struct NodeEntry {
    kind: AudioNodeKind,
    inputs: Vec<AudioNodeId>,
    outputs: Vec<AudioNodeId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvalState {
    Unvisited,
    Visiting,
    Done,
}

#[allow(dead_code)]
pub struct AudioGraph {
    sample_rate: f32,
    rendered_samples: u64,
    state: AudioContextState,
    nodes: Vec<NodeEntry>,
    eval_state: Vec<EvalState>,
    cache_l: Vec<[f32; RENDER_QUANTUM]>,
    cache_r: Vec<[f32; RENDER_QUANTUM]>,
}

#[allow(dead_code)]
impl AudioGraph {
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            DEFAULT_SAMPLE_RATE
        };
        let mut graph = Self {
            sample_rate: sr,
            rendered_samples: 0,
            state: AudioContextState::Suspended,
            nodes: Vec::with_capacity(16),
            eval_state: Vec::with_capacity(16),
            cache_l: Vec::with_capacity(16),
            cache_r: Vec::with_capacity(16),
        };
        let _ = graph.push_node(AudioNodeKind::Destination);
        graph
    }

    pub fn destination() -> AudioNodeId {
        AudioNodeId(0)
    }

    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    pub fn current_time(&self) -> f64 {
        (self.rendered_samples as f64) / (self.sample_rate as f64)
    }

    pub fn state(&self) -> AudioContextState {
        self.state
    }

    pub fn set_state(&mut self, state: AudioContextState) {
        self.state = state;
    }

    pub fn create_oscillator(&mut self) -> AudioNodeId {
        self.push_node(AudioNodeKind::Oscillator {
            wave: OscillatorType::Sine,
            frequency: AudioParam::new(440.0),
            detune: AudioParam::new(0.0),
            phase: 0.0,
            start_time: None,
            stop_time: None,
        })
    }

    pub fn create_gain(&mut self) -> AudioNodeId {
        self.push_node(AudioNodeKind::Gain {
            gain: AudioParam::new(1.0),
        })
    }

    pub fn create_biquad_filter(&mut self) -> AudioNodeId {
        self.push_node(AudioNodeKind::BiquadFilter {
            kind: BiquadFilterType::Lowpass,
            frequency: AudioParam::new(350.0),
            q: AudioParam::new(1.0),
            gain_db: AudioParam::new(0.0),
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        })
    }

    pub fn create_buffer_source(
        &mut self,
        channels: Vec<Vec<f32>>,
        sample_rate: f32,
    ) -> AudioNodeId {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            self.sample_rate
        };
        self.push_node(AudioNodeKind::BufferSource {
            channels,
            sample_rate: sr,
            looping: false,
            playback_rate: AudioParam::new(1.0),
            cursor: 0.0,
            start_time: None,
            stop_time: None,
        })
    }

    pub fn create_analyser(&mut self, fft_size: usize) -> AudioNodeId {
        let size = normalize_fft_size(fft_size);
        self.push_node(AudioNodeKind::Analyser {
            fft_size: size,
            ring: vec![0.0; size],
            write_pos: 0,
        })
    }

    pub fn connect(&mut self, src: AudioNodeId, dst: AudioNodeId) -> bool {
        let src_idx = src.0 as usize;
        let dst_idx = dst.0 as usize;
        if src_idx >= self.nodes.len()
            || dst_idx >= self.nodes.len()
            || src == dst
            || src == Self::destination()
        {
            return false;
        }
        if self.nodes[dst_idx].inputs.contains(&src) {
            return true;
        }
        if self.path_exists(dst_idx, src_idx) {
            return false;
        }
        self.nodes[dst_idx].inputs.push(src);
        self.nodes[src_idx].outputs.push(dst);
        true
    }

    pub fn disconnect(&mut self, src: AudioNodeId) {
        let src_idx = src.0 as usize;
        if src_idx >= self.nodes.len() {
            return;
        }
        let old_outputs = std::mem::take(&mut self.nodes[src_idx].outputs);
        for dst in old_outputs {
            if let Some(entry) = self.nodes.get_mut(dst.0 as usize) {
                entry.inputs.retain(|&id| id != src);
            }
        }
    }

    pub fn node_mut(&mut self, id: AudioNodeId) -> Option<&mut AudioNodeKind> {
        self.nodes.get_mut(id.0 as usize).map(|entry| &mut entry.kind)
    }

    pub fn node(&self, id: AudioNodeId) -> Option<&AudioNodeKind> {
        self.nodes.get(id.0 as usize).map(|entry| &entry.kind)
    }

    pub fn analyser_time_domain(&self, id: AudioNodeId, out: &mut [f32]) -> bool {
        let Some(AudioNodeKind::Analyser {
            fft_size,
            ring,
            write_pos,
        }) = self.node(id)
        else {
            return false;
        };
        let n = (*fft_size).min(ring.len());
        if n == 0 {
            return true;
        }
        let count = out.len().min(n);
        let start = (*write_pos + n - count) % n;
        for (i, slot) in out.iter_mut().take(count).enumerate() {
            *slot = ring[(start + i) % n];
        }
        true
    }

    pub fn analyser_byte_frequency(&self, id: AudioNodeId, out: &mut [u8]) -> bool {
        let Some(AudioNodeKind::Analyser {
            fft_size,
            ring,
            write_pos,
        }) = self.node(id)
        else {
            return false;
        };
        let n = normalize_fft_size(*fft_size);
        if ring.len() < n {
            return false;
        }
        let mut re = vec![0.0f64; n];
        let mut im = vec![0.0f64; n];
        let n_f64 = n as f64;
        for i in 0..n {
            let sample = ring[(*write_pos + i) % n] as f64;
            let phase = TAU * (i as f64) / n_f64;
            let window = 0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos();
            re[i] = sample * window;
        }
        fft_radix2_in_place(&mut re, &mut im);

        let bin_count = (n / 2).min(out.len());
        let db_range = ANALYSER_MAX_DECIBELS - ANALYSER_MIN_DECIBELS;
        for (k, slot) in out.iter_mut().take(bin_count).enumerate() {
            let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() / n_f64;
            let db = if mag > 1e-20 {
                20.0 * mag.log10()
            } else {
                ANALYSER_MIN_DECIBELS
            };
            let norm = ((db - ANALYSER_MIN_DECIBELS) / db_range).clamp(0.0, 1.0);
            *slot = (norm * 255.0).round() as u8;
        }
        true
    }

    pub fn render_quantum(
        &mut self,
        out_l: &mut [f32; RENDER_QUANTUM],
        out_r: &mut [f32; RENDER_QUANTUM],
    ) {
        if self.state == AudioContextState::Closed {
            out_l.fill(0.0);
            out_r.fill(0.0);
            return;
        }

        let node_count = self.nodes.len();
        if self.eval_state.len() != node_count {
            self.eval_state.resize(node_count, EvalState::Unvisited);
            self.cache_l.resize(node_count, [0.0; RENDER_QUANTUM]);
            self.cache_r.resize(node_count, [0.0; RENDER_QUANTUM]);
        }
        self.eval_state.fill(EvalState::Unvisited);

        let quantum_start = self.current_time();
        self.eval_node(0, quantum_start);

        // Pull side-branch analysers not wired into Destination so live metering still updates.
        for idx in 1..node_count {
            if self.eval_state[idx] == EvalState::Unvisited
                && matches!(self.nodes[idx].kind, AudioNodeKind::Analyser { .. })
            {
                self.eval_node(idx, quantum_start);
            }
        }

        out_l.copy_from_slice(&self.cache_l[0]);
        out_r.copy_from_slice(&self.cache_r[0]);
        self.rendered_samples = self.rendered_samples.saturating_add(RENDER_QUANTUM as u64);
    }

    fn push_node(&mut self, kind: AudioNodeKind) -> AudioNodeId {
        let id = AudioNodeId(self.nodes.len() as u32);
        self.nodes.push(NodeEntry {
            kind,
            inputs: Vec::new(),
            outputs: Vec::new(),
        });
        self.eval_state.push(EvalState::Unvisited);
        self.cache_l.push([0.0; RENDER_QUANTUM]);
        self.cache_r.push([0.0; RENDER_QUANTUM]);
        id
    }

    fn path_exists(&self, from: usize, target: usize) -> bool {
        let mut visited = vec![false; self.nodes.len()];
        let mut stack = vec![from];
        while let Some(curr) = stack.pop() {
            if curr == target {
                return true;
            }
            if visited[curr] {
                continue;
            }
            visited[curr] = true;
            for &next in &self.nodes[curr].outputs {
                let next_idx = next.0 as usize;
                if next_idx < self.nodes.len() && !visited[next_idx] {
                    stack.push(next_idx);
                }
            }
        }
        false
    }

    fn eval_node(&mut self, idx: usize, quantum_start: f64) {
        match self.eval_state[idx] {
            EvalState::Done | EvalState::Visiting => return,
            EvalState::Unvisited => {
                self.eval_state[idx] = EvalState::Visiting;
                self.cache_l[idx] = [0.0; RENDER_QUANTUM];
                self.cache_r[idx] = [0.0; RENDER_QUANTUM];
            }
        }

        let mut sum_l = [0.0f32; RENDER_QUANTUM];
        let mut sum_r = [0.0f32; RENDER_QUANTUM];
        let input_count = self.nodes[idx].inputs.len();
        for k in 0..input_count {
            let in_idx = self.nodes[idx].inputs[k].0 as usize;
            if in_idx >= self.nodes.len() {
                continue;
            }
            self.eval_node(in_idx, quantum_start);
            let src_l = &self.cache_l[in_idx];
            let src_r = &self.cache_r[in_idx];
            for i in 0..RENDER_QUANTUM {
                sum_l[i] += src_l[i];
                sum_r[i] += src_r[i];
            }
        }

        let mut out_l = [0.0f32; RENDER_QUANTUM];
        let mut out_r = [0.0f32; RENDER_QUANTUM];
        let sr = self.sample_rate as f64;
        let inv_sr = 1.0 / sr;

        match &mut self.nodes[idx].kind {
            AudioNodeKind::Destination => {
                out_l = sum_l;
                out_r = sum_r;
            }
            AudioNodeKind::Oscillator {
                wave,
                frequency,
                detune,
                phase,
                start_time,
                stop_time,
            } => {
                if let Some(st) = *start_time {
                    let wave_kind = *wave;
                    let stop = *stop_time;
                    let mut p = *phase;
                    for i in 0..RENDER_QUANTUM {
                        let t = quantum_start + (i as f64) * inv_sr;
                        if t < st || stop.is_some_and(|et| t >= et) {
                            continue;
                        }
                        let base_freq = frequency.sample_at(t) as f64;
                        let detune_cents = detune.sample_at(t) as f64;
                        let freq = if base_freq.is_finite() && detune_cents.is_finite() {
                            base_freq * 2.0_f64.powf(detune_cents / 1200.0)
                        } else {
                            0.0
                        };
                        let sample = oscillator_sample(wave_kind, p);
                        out_l[i] = sample;
                        out_r[i] = sample;
                        if freq.is_finite() {
                            p = (p + freq * inv_sr).rem_euclid(1.0);
                        }
                    }
                    *phase = p;
                }
            }
            AudioNodeKind::Gain { gain } => {
                if gain.has_automation() {
                    for i in 0..RENDER_QUANTUM {
                        let t = quantum_start + (i as f64) * inv_sr;
                        let g = gain.sample_at(t);
                        out_l[i] = sum_l[i] * g;
                        out_r[i] = sum_r[i] * g;
                    }
                } else {
                    let g = gain.value;
                    for i in 0..RENDER_QUANTUM {
                        out_l[i] = sum_l[i] * g;
                        out_r[i] = sum_r[i] * g;
                    }
                }
            }
            AudioNodeKind::BiquadFilter {
                kind,
                frequency,
                q,
                gain_db,
                z1_l,
                z2_l,
                z1_r,
                z2_r,
            } => {
                let filter_kind = *kind;
                let automated =
                    frequency.has_automation() || q.has_automation() || gain_db.has_automation();
                let mut coeffs = if automated {
                    BiquadCoeffs::IDENTITY
                } else {
                    BiquadCoeffs::compute(
                        filter_kind,
                        sr,
                        frequency.value as f64,
                        q.value as f64,
                        gain_db.value as f64,
                    )
                };
                for i in 0..RENDER_QUANTUM {
                    if automated {
                        let t = quantum_start + (i as f64) * inv_sr;
                        coeffs = BiquadCoeffs::compute(
                            filter_kind,
                            sr,
                            frequency.sample_at(t) as f64,
                            q.sample_at(t) as f64,
                            gain_db.sample_at(t) as f64,
                        );
                    }
                    let xl = sum_l[i] as f64;
                    let yl = coeffs.b0 * xl + *z1_l;
                    *z1_l = flush_denormal(coeffs.b1 * xl - coeffs.a1 * yl + *z2_l);
                    *z2_l = flush_denormal(coeffs.b2 * xl - coeffs.a2 * yl);
                    out_l[i] = yl as f32;

                    let xr = sum_r[i] as f64;
                    let yr = coeffs.b0 * xr + *z1_r;
                    *z1_r = flush_denormal(coeffs.b1 * xr - coeffs.a1 * yr + *z2_r);
                    *z2_r = flush_denormal(coeffs.b2 * xr - coeffs.a2 * yr);
                    out_r[i] = yr as f32;
                }
            }
            AudioNodeKind::BufferSource {
                channels,
                sample_rate: buf_sr,
                looping,
                playback_rate,
                cursor,
                start_time,
                stop_time,
            } => {
                let frame_len = channels.first().map_or(0, Vec::len);
                if let (Some(st), true) = (*start_time, frame_len > 0) {
                    let stop = *stop_time;
                    let is_looping = *looping;
                    let ratio = (*buf_sr as f64) * inv_sr;
                    let ch0 = &channels[0];
                    let ch1 = channels.get(1).filter(|c| !c.is_empty());
                    let mut pos = *cursor;
                    for i in 0..RENDER_QUANTUM {
                        let t = quantum_start + (i as f64) * inv_sr;
                        if t < st || stop.is_some_and(|et| t >= et) {
                            continue;
                        }
                        let rate = playback_rate.sample_at(t) as f64;
                        let step = if rate.is_finite() { ratio * rate } else { 0.0 };
                        if is_looping {
                            pos = pos.rem_euclid(frame_len as f64);
                            let sl = sample_channel_loop(ch0, pos);
                            let sr_sample = match ch1 {
                                Some(right) => sample_channel_loop(right, pos),
                                None => sl,
                            };
                            out_l[i] = sl;
                            out_r[i] = sr_sample;
                            pos = (pos + step).rem_euclid(frame_len as f64);
                        } else if pos >= 0.0 && pos < frame_len as f64 {
                            let sl = sample_channel_oneshot(ch0, pos);
                            let sr_sample = match ch1 {
                                Some(right) => sample_channel_oneshot(right, pos),
                                None => sl,
                            };
                            out_l[i] = sl;
                            out_r[i] = sr_sample;
                            pos += step;
                        }
                    }
                    *cursor = pos;
                }
            }
            AudioNodeKind::Analyser {
                fft_size,
                ring,
                write_pos,
            } => {
                let n = (*fft_size).min(ring.len());
                if n > 0 {
                    let mut wp = *write_pos % n;
                    for i in 0..RENDER_QUANTUM {
                        ring[wp] = 0.5 * (sum_l[i] + sum_r[i]);
                        wp = (wp + 1) % n;
                    }
                    *write_pos = wp;
                }
                out_l = sum_l;
                out_r = sum_r;
            }
        }

        self.cache_l[idx] = out_l;
        self.cache_r[idx] = out_r;
        self.eval_state[idx] = EvalState::Done;
    }
}

#[derive(Clone, Copy)]
struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl BiquadCoeffs {
    const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    fn compute(kind: BiquadFilterType, sample_rate: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        if !sample_rate.is_finite() || sample_rate <= 0.0 || !freq.is_finite() {
            return Self::IDENTITY;
        }
        let nyquist = 0.5 * sample_rate;
        let f0 = freq.clamp(1.0, (nyquist * 0.999).max(1.0));
        let w0 = TAU * f0 / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let q_safe = if q.is_finite() { q.max(1e-4) } else { 1.0 };
        let gain_safe = if gain_db.is_finite() { gain_db } else { 0.0 };
        let alpha = sin_w0 / (2.0 * q_safe);

        let (b0, b1, b2, a0, a1, a2) = match kind {
            BiquadFilterType::Lowpass => {
                let half = 0.5 * (1.0 - cos_w0);
                (half, 1.0 - cos_w0, half, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
            }
            BiquadFilterType::Highpass => {
                let half = 0.5 * (1.0 + cos_w0);
                (half, -(1.0 + cos_w0), half, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
            }
            BiquadFilterType::Bandpass => {
                (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
            }
            BiquadFilterType::Notch => {
                (1.0, -2.0 * cos_w0, 1.0, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
            }
            BiquadFilterType::Peaking => {
                let amp = 10.0_f64.powf(gain_safe / 40.0).max(1e-6);
                (
                    1.0 + alpha * amp,
                    -2.0 * cos_w0,
                    1.0 - alpha * amp,
                    1.0 + alpha / amp,
                    -2.0 * cos_w0,
                    1.0 - alpha / amp,
                )
            }
        };

        if !a0.is_finite() || a0.abs() < 1e-18 {
            return Self::IDENTITY;
        }
        let inv_a0 = 1.0 / a0;
        Self {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
        }
    }
}

#[inline]
fn flush_denormal(v: f64) -> f64 {
    if v.abs() < 1e-30 {
        0.0
    } else {
        v
    }
}

#[inline]
fn oscillator_sample(wave: OscillatorType, phase: f64) -> f32 {
    match wave {
        OscillatorType::Sine => (TAU * phase).sin() as f32,
        OscillatorType::Square => {
            if phase < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        OscillatorType::Sawtooth => (2.0 * phase - 1.0) as f32,
        OscillatorType::Triangle => {
            let v = if phase < 0.25 {
                4.0 * phase
            } else if phase < 0.75 {
                2.0 - 4.0 * phase
            } else {
                4.0 * phase - 4.0
            };
            v as f32
        }
    }
}

#[inline]
fn sample_channel_loop(samples: &[f32], pos: f64) -> f32 {
    let len = samples.len();
    let idx0 = (pos.floor() as usize) % len;
    let idx1 = (idx0 + 1) % len;
    let frac = (pos - pos.floor()) as f32;
    samples[idx0] + (samples[idx1] - samples[idx0]) * frac
}

#[inline]
fn sample_channel_oneshot(samples: &[f32], pos: f64) -> f32 {
    let idx0 = pos.floor() as usize;
    if idx0 >= samples.len() {
        return 0.0;
    }
    let frac = (pos - (idx0 as f64)) as f32;
    let s0 = samples[idx0];
    let s1 = samples.get(idx0 + 1).copied().unwrap_or(0.0);
    s0 + (s1 - s0) * frac
}

fn normalize_fft_size(fft_size: usize) -> usize {
    if fft_size == 0 {
        return DEFAULT_FFT_SIZE;
    }
    let clamped = fft_size.clamp(MIN_FFT_SIZE, MAX_FFT_SIZE);
    if clamped.is_power_of_two() {
        clamped
    } else {
        clamped.next_power_of_two().min(MAX_FFT_SIZE)
    }
}

fn fft_radix2_in_place(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    if n < 2 || !n.is_power_of_two() {
        return;
    }

    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = -TAU / (len as f64);
        let w_len_re = angle.cos();
        let w_len_im = angle.sin();
        let mut start = 0usize;
        while start < n {
            let mut w_re = 1.0f64;
            let mut w_im = 0.0f64;
            for k in 0..half {
                let u_re = re[start + k];
                let u_im = im[start + k];
                let v_re = re[start + k + half] * w_re - im[start + k + half] * w_im;
                let v_im = re[start + k + half] * w_im + im[start + k + half] * w_re;
                re[start + k] = u_re + v_re;
                im[start + k] = u_im + v_im;
                re[start + k + half] = u_re - v_re;
                im[start + k + half] = u_im - v_im;
                let next_re = w_re * w_len_re - w_im * w_len_im;
                let next_im = w_re * w_len_im + w_im * w_len_re;
                w_re = next_re;
                w_im = next_im;
            }
            start += len;
        }
        len <<= 1;
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn enter_mta() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(format!("CoInitializeEx failed: 0x{:08x}", hr.0 as u32))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct CoTaskMemWaveFormat(*mut WAVEFORMATEX);

impl Drop for CoTaskMemWaveFormat {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0 as *const c_void));
            }
        }
    }
}

struct WinEvent {
    handle: HANDLE,
}

// Win32 kernel Event handles are thread-safe for SetEvent, WaitForMultipleObjects, and CloseHandle.
unsafe impl Send for WinEvent {}
unsafe impl Sync for WinEvent {}

impl WinEvent {
    fn new(manual_reset: bool) -> Result<Self, String> {
        let handle = unsafe { CreateEventW(None, manual_reset, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        Ok(Self { handle })
    }

    fn signal(&self) {
        let _ = unsafe { SetEvent(self.handle) };
    }

    fn raw(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WasapiSampleFormat {
    Float32,
    Pcm16,
    Pcm24,
    Pcm32,
}

#[derive(Clone, Copy, Debug)]
struct MixFormatInfo {
    sample_rate: u32,
    channels: u16,
    block_align: u16,
    sample_format: WasapiSampleFormat,
}

fn parse_mix_format(ptr: *const WAVEFORMATEX) -> Result<MixFormatInfo, String> {
    if ptr.is_null() {
        return Err("WASAPI GetMixFormat returned null".to_string());
    }
    let wfex = unsafe { ptr::read_unaligned(ptr) };
    let format_tag = wfex.wFormatTag;
    let channels = wfex.nChannels;
    let sample_rate = wfex.nSamplesPerSec;
    let bits_per_sample = wfex.wBitsPerSample;
    let block_align = wfex.nBlockAlign;
    let cb_size = wfex.cbSize;

    if sample_rate == 0 || channels == 0 || block_align == 0 {
        return Err("invalid WASAPI mix format dimensions".to_string());
    }

    let sample_format = match format_tag {
        WAVE_FORMAT_IEEE_FLOAT_TAG if bits_per_sample == 32 => WasapiSampleFormat::Float32,
        WAVE_FORMAT_PCM_TAG if bits_per_sample == 16 => WasapiSampleFormat::Pcm16,
        WAVE_FORMAT_PCM_TAG if bits_per_sample == 24 => WasapiSampleFormat::Pcm24,
        WAVE_FORMAT_PCM_TAG if bits_per_sample == 32 => WasapiSampleFormat::Pcm32,
        WAVE_FORMAT_EXTENSIBLE_TAG if cb_size >= 22 => {
            let ext = unsafe { ptr::read_unaligned(ptr.cast::<WAVEFORMATEXTENSIBLE>()) };
            let sub_format: GUID = ext.SubFormat;
            if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits_per_sample == 32 {
                WasapiSampleFormat::Float32
            } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM && bits_per_sample == 16 {
                WasapiSampleFormat::Pcm16
            } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM && bits_per_sample == 24 {
                WasapiSampleFormat::Pcm24
            } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM && bits_per_sample == 32 {
                WasapiSampleFormat::Pcm32
            } else {
                return Err(format!(
                    "unsupported WASAPI extensible mix format (bits={bits_per_sample})"
                ));
            }
        }
        _ => {
            return Err(format!(
                "unsupported WASAPI mix format (tag=0x{format_tag:04x}, bits={bits_per_sample})"
            ));
        }
    };

    let bytes_per_sample = match sample_format {
        WasapiSampleFormat::Pcm16 => 2usize,
        WasapiSampleFormat::Pcm24 => 3usize,
        WasapiSampleFormat::Float32 | WasapiSampleFormat::Pcm32 => 4usize,
    };
    if (block_align as usize) < (channels as usize) * bytes_per_sample {
        return Err("WASAPI mix format block alignment smaller than frame size".to_string());
    }

    Ok(MixFormatInfo {
        sample_rate,
        channels,
        block_align,
        sample_format,
    })
}

struct QuantumPuller {
    q_l: [f32; RENDER_QUANTUM],
    q_r: [f32; RENDER_QUANTUM],
    pos: usize,
    available: usize,
    resampler_init: bool,
    cur_l: f32,
    cur_r: f32,
    next_l: f32,
    next_r: f32,
    frac: f64,
}

impl QuantumPuller {
    fn new() -> Self {
        Self {
            q_l: [0.0; RENDER_QUANTUM],
            q_r: [0.0; RENDER_QUANTUM],
            pos: 0,
            available: 0,
            resampler_init: false,
            cur_l: 0.0,
            cur_r: 0.0,
            next_l: 0.0,
            next_r: 0.0,
            frac: 0.0,
        }
    }

    fn pull_source_sample(&mut self, graph: &mut AudioGraph) -> (f32, f32) {
        if self.pos >= self.available {
            graph.render_quantum(&mut self.q_l, &mut self.q_r);
            self.pos = 0;
            self.available = RENDER_QUANTUM;
        }
        let sample = (self.q_l[self.pos], self.q_r[self.pos]);
        self.pos += 1;
        sample
    }

    fn fill_device_frames(
        &mut self,
        graph: &mut AudioGraph,
        device_sr: u32,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> bool {
        if graph.state() != AudioContextState::Running {
            return false;
        }
        let frames = out_l.len().min(out_r.len());
        let graph_sr = graph.sample_rate() as f64;
        let dev_sr = device_sr as f64;

        if (graph_sr - dev_sr).abs() < 0.5 {
            self.resampler_init = false;
            for i in 0..frames {
                let (l, r) = self.pull_source_sample(graph);
                out_l[i] = l;
                out_r[i] = r;
            }
        } else {
            let step = graph_sr / dev_sr;
            if !self.resampler_init {
                let (l0, r0) = self.pull_source_sample(graph);
                let (l1, r1) = self.pull_source_sample(graph);
                self.cur_l = l0;
                self.cur_r = r0;
                self.next_l = l1;
                self.next_r = r1;
                self.frac = 0.0;
                self.resampler_init = true;
            }
            for i in 0..frames {
                let f = self.frac as f32;
                out_l[i] = self.cur_l + (self.next_l - self.cur_l) * f;
                out_r[i] = self.cur_r + (self.next_r - self.cur_r) * f;
                self.frac += step;
                while self.frac >= 1.0 {
                    self.frac -= 1.0;
                    self.cur_l = self.next_l;
                    self.cur_r = self.next_r;
                    let (nl, nr) = self.pull_source_sample(graph);
                    self.next_l = nl;
                    self.next_r = nr;
                }
            }
        }
        true
    }
}

#[inline]
fn clamp_audio_sample(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn map_stereo_to_channel(l: f32, r: f32, ch: usize, total_channels: usize) -> f32 {
    if total_channels == 1 {
        0.5 * (l + r)
    } else if ch == 0 {
        l
    } else if ch == 1 {
        r
    } else {
        0.0
    }
}

unsafe fn write_stereo_to_wasapi_buffer(
    dst: *mut u8,
    frames: usize,
    fmt: MixFormatInfo,
    left: &[f32],
    right: &[f32],
) {
    let stride = fmt.block_align as usize;
    let Some(total_bytes) = frames.checked_mul(stride) else {
        return;
    };
    if dst.is_null() || total_bytes == 0 {
        return;
    }
    let out = std::slice::from_raw_parts_mut(dst, total_bytes);
    let channels = fmt.channels as usize;

    for f in 0..frames {
        let l = clamp_audio_sample(left[f]);
        let r = clamp_audio_sample(right[f]);
        let base = f * stride;
        match fmt.sample_format {
            WasapiSampleFormat::Float32 => {
                for ch in 0..channels {
                    let s = map_stereo_to_channel(l, r, ch, channels);
                    let off = base + ch * 4;
                    out[off..off + 4].copy_from_slice(&s.to_le_bytes());
                }
            }
            WasapiSampleFormat::Pcm16 => {
                for ch in 0..channels {
                    let s = map_stereo_to_channel(l, r, ch, channels);
                    let pcm = (s * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
                    let off = base + ch * 2;
                    out[off..off + 2].copy_from_slice(&pcm.to_le_bytes());
                }
            }
            WasapiSampleFormat::Pcm24 => {
                for ch in 0..channels {
                    let s = map_stereo_to_channel(l, r, ch, channels);
                    let pcm = (s * 8_388_607.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
                    let bytes = pcm.to_le_bytes();
                    let off = base + ch * 3;
                    out[off..off + 3].copy_from_slice(&bytes[..3]);
                }
            }
            WasapiSampleFormat::Pcm32 => {
                for ch in 0..channels {
                    let s = map_stereo_to_channel(l, r, ch, channels) as f64;
                    let pcm = (s * 2_147_483_647.0)
                        .round()
                        .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                    let off = base + ch * 4;
                    out[off..off + 4].copy_from_slice(&pcm.to_le_bytes());
                }
            }
        }
    }
}

fn probe_default_audio_endpoint_inner() -> Option<(u32, u16)> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
        let mix_ptr = client.GetMixFormat().ok()?;
        let _mix_guard = CoTaskMemWaveFormat(mix_ptr);
        if mix_ptr.is_null() {
            return None;
        }
        let wfex = ptr::read_unaligned(mix_ptr);
        let sr = wfex.nSamplesPerSec;
        let ch = wfex.nChannels;
        if sr == 0 || ch == 0 {
            return None;
        }
        Some((sr, ch))
    }
}

#[allow(dead_code)]
pub fn probe_default_audio_endpoint() -> Option<(u32, u16)> {
    let _com = ComGuard::enter_mta().ok()?;
    probe_default_audio_endpoint_inner()
}

fn run_wasapi_render_loop(
    graph: Arc<Mutex<AudioGraph>>,
    stop_flag: Arc<AtomicBool>,
    stop_event: Arc<WinEvent>,
    ready_tx: mpsc::SyncSender<Result<(u32, u16), String>>,
) {
    let _com = match ComGuard::enter_mta() {
        Ok(guard) => guard,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    run_wasapi_render_session(graph, stop_flag, stop_event, ready_tx);
}

fn open_wasapi_stream() -> Result<(IAudioClient, IAudioRenderClient, WinEvent, MixFormatInfo, u32), String> {
    let client: IAudioClient = unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("MMDeviceEnumerator creation failed: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
        device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("IAudioClient activation failed: {e}"))?
    };

    let mix_ptr = unsafe {
        client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat failed: {e}"))?
    };
    let _mix_guard = CoTaskMemWaveFormat(mix_ptr);
    let fmt = parse_mix_format(mix_ptr)?;

    let mut default_period = 0i64;
    unsafe {
        let _ = client.GetDevicePeriod(Some(&mut default_period), None);
    }
    let buffer_hns = WASAPI_BUFFER_DURATION_HNS.max(default_period);

    unsafe {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                buffer_hns,
                0,
                mix_ptr,
                None,
            )
            .map_err(|e| format!("IAudioClient::Initialize failed: {e}"))?;
    }

    let buf_event = WinEvent::new(false)?;
    let (buffer_frames, render_client) = unsafe {
        client
            .SetEventHandle(buf_event.raw())
            .map_err(|e| format!("IAudioClient::SetEventHandle failed: {e}"))?;

        let buffer_frames = client
            .GetBufferSize()
            .map_err(|e| format!("IAudioClient::GetBufferSize failed: {e}"))?;
        let render_client: IAudioRenderClient = client
            .GetService()
            .map_err(|e| format!("IAudioClient::GetService<IAudioRenderClient> failed: {e}"))?;

        if buffer_frames > 0 && render_client.GetBuffer(buffer_frames).is_ok() {
            let _ = render_client.ReleaseBuffer(buffer_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
        }

        client
            .Start()
            .map_err(|e| format!("IAudioClient::Start failed: {e}"))?;

        (buffer_frames, render_client)
    };

    Ok((client, render_client, buf_event, fmt, buffer_frames))
}

fn run_wasapi_render_session(
    graph: Arc<Mutex<AudioGraph>>,
    stop_flag: Arc<AtomicBool>,
    stop_event: Arc<WinEvent>,
    ready_tx: mpsc::SyncSender<Result<(u32, u16), String>>,
) {
    let (client, render_client, buf_event, fmt, buffer_frames) = match open_wasapi_stream() {
        Ok(parts) => {
            let _ = ready_tx.send(Ok((parts.3.sample_rate, parts.3.channels)));
            parts
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let handles = [stop_event.raw(), buf_event.raw()];
    let mut puller = QuantumPuller::new();
    let mut scratch_l = vec![0.0f32; buffer_frames as usize];
    let mut scratch_r = vec![0.0f32; buffer_frames as usize];

    while !stop_flag.load(Ordering::Acquire) {
        let wait = unsafe { WaitForMultipleObjects(&handles, false, WASAPI_WAIT_TIMEOUT_MS) };
        if wait == WAIT_OBJECT_0 || stop_flag.load(Ordering::Acquire) {
            break;
        }
        if wait != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) && wait != WAIT_TIMEOUT {
            break;
        }

        let padding = match unsafe { client.GetCurrentPadding() } {
            Ok(p) => p,
            Err(_) => break,
        };
        let frames_available = buffer_frames.saturating_sub(padding);
        if frames_available == 0 {
            continue;
        }

        let frames_usize = frames_available as usize;
        if scratch_l.len() < frames_usize {
            scratch_l.resize(frames_usize, 0.0);
            scratch_r.resize(frames_usize, 0.0);
        }

        let has_audio = match graph.lock() {
            Ok(mut guard) => puller.fill_device_frames(
                &mut guard,
                fmt.sample_rate,
                &mut scratch_l[..frames_usize],
                &mut scratch_r[..frames_usize],
            ),
            Err(_) => false,
        };

        let dst_ptr = match unsafe { render_client.GetBuffer(frames_available) } {
            Ok(ptr) => ptr,
            Err(_) => break,
        };

        let release_res = if has_audio && !dst_ptr.is_null() {
            unsafe {
                write_stereo_to_wasapi_buffer(
                    dst_ptr,
                    frames_usize,
                    fmt,
                    &scratch_l[..frames_usize],
                    &scratch_r[..frames_usize],
                );
                render_client.ReleaseBuffer(frames_available, 0)
            }
        } else {
            unsafe {
                render_client.ReleaseBuffer(frames_available, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
            }
        };

        if release_res.is_err() {
            break;
        }
    }

    unsafe {
        let _ = client.Stop();
        let _ = client.Reset();
    }
}

#[allow(dead_code)]
pub struct WasapiOutput {
    stop_flag: Arc<AtomicBool>,
    stop_event: Arc<WinEvent>,
    thread: Option<JoinHandle<()>>,
    sample_rate: u32,
    channels: u16,
}

#[allow(dead_code)]
impl WasapiOutput {
    pub fn start(graph: Arc<Mutex<AudioGraph>>) -> Result<Self, String> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_event = Arc::new(WinEvent::new(true)?);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(u32, u16), String>>(1);

        let thread_stop_flag = Arc::clone(&stop_flag);
        let thread_stop_event = Arc::clone(&stop_event);
        let handle = thread::Builder::new()
            .name("madify-wasapi-audio".to_string())
            .spawn(move || {
                run_wasapi_render_loop(graph, thread_stop_flag, thread_stop_event, ready_tx);
            })
            .map_err(|e| format!("failed to spawn WASAPI render thread: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok((sample_rate, channels))) => Ok(Self {
                stop_flag,
                stop_event,
                thread: Some(handle),
                sample_rate,
                channels,
            }),
            Ok(Err(err)) => {
                stop_flag.store(true, Ordering::Release);
                stop_event.signal();
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                stop_event.signal();
                let _ = handle.join();
                Err("WASAPI audio thread terminated before initialization".to_string())
            }
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn close(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.stop_event.signal();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WasapiOutput {
    fn drop(&mut self) {
        self.close();
    }
}

#[allow(dead_code)]
pub struct WebAudioEngine {
    graph: Arc<Mutex<AudioGraph>>,
    output: Option<WasapiOutput>,
}

#[allow(dead_code)]
impl WebAudioEngine {
    pub fn new(sample_rate: Option<f32>) -> Self {
        let resolved_sr = sample_rate
            .filter(|sr| sr.is_finite() && *sr > 0.0)
            .or_else(|| probe_default_audio_endpoint().map(|(sr, _)| sr as f32))
            .unwrap_or(DEFAULT_SAMPLE_RATE);
        Self {
            graph: Arc::new(Mutex::new(AudioGraph::new(resolved_sr))),
            output: None,
        }
    }

    pub fn graph(&self) -> &Arc<Mutex<AudioGraph>> {
        &self.graph
    }

    pub fn resume(&mut self) -> Result<(), String> {
        {
            let mut guard = self
                .graph
                .lock()
                .map_err(|_| "AudioGraph mutex poisoned".to_string())?;
            if guard.state() == AudioContextState::Closed {
                return Err("AudioContext is closed".to_string());
            }
            guard.set_state(AudioContextState::Running);
        }

        if self.output.is_none() {
            if let Ok(output) = WasapiOutput::start(Arc::clone(&self.graph)) {
                self.output = Some(output);
            }
        }
        Ok(())
    }

    pub fn suspend(&mut self) {
        if let Some(mut out) = self.output.take() {
            out.close();
        }
        if let Ok(mut guard) = self.graph.lock() {
            if guard.state() != AudioContextState::Closed {
                guard.set_state(AudioContextState::Suspended);
            }
        }
    }

    pub fn close(&mut self) {
        if let Some(mut out) = self.output.take() {
            out.close();
        }
        if let Ok(mut guard) = self.graph.lock() {
            guard.set_state(AudioContextState::Closed);
        }
    }
}

impl Drop for WebAudioEngine {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase4b_wasapi_endpoint_probe_and_webaudio_dsp_graph_fft_biquad() {
        if let Some((sr, ch)) = probe_default_audio_endpoint() {
            assert!(sr >= 8000, "unexpected WASAPI sample rate: {sr}");
            assert!(ch >= 1, "unexpected WASAPI channel count: {ch}");
        }

        // 1. Sine 1000 Hz -> Gain(0.5) -> Analyser(512) -> Destination at 48 kHz.
        let mut graph = AudioGraph::new(48_000.0);
        let osc = graph.create_oscillator();
        let gain = graph.create_gain();
        let analyser = graph.create_analyser(512);

        if let Some(AudioNodeKind::Oscillator {
            wave,
            frequency,
            start_time,
            ..
        }) = graph.node_mut(osc)
        {
            *wave = OscillatorType::Sine;
            frequency.value = 1000.0;
            *start_time = Some(0.0);
        }
        if let Some(AudioNodeKind::Gain { gain: g }) = graph.node_mut(gain) {
            g.value = 0.5;
        }

        assert!(graph.connect(osc, gain));
        assert!(graph.connect(gain, analyser));
        assert!(graph.connect(analyser, AudioGraph::destination()));
        assert!(!graph.connect(analyser, osc), "cycle must be rejected");
        assert!(!graph.connect(gain, gain), "self-loop must be rejected");

        let mut peak = 0.0f32;
        let mut sum_sq = 0.0f64;
        let mut out_l = [0.0f32; RENDER_QUANTUM];
        let mut out_r = [0.0f32; RENDER_QUANTUM];
        for _ in 0..16 {
            graph.render_quantum(&mut out_l, &mut out_r);
            for i in 0..RENDER_QUANTUM {
                assert!((out_l[i] - out_r[i]).abs() < 1e-6);
                let v = out_l[i];
                peak = peak.max(v.abs());
                sum_sq += (v as f64) * (v as f64);
            }
        }

        let expected_time = (16 * RENDER_QUANTUM) as f64 / 48_000.0;
        assert!((graph.current_time() - expected_time).abs() < 1e-9);
        assert!(
            (peak - 0.5).abs() < 0.01,
            "expected peak amplitude ~0.5, got {peak}"
        );
        let rms = (sum_sq / (16 * RENDER_QUANTUM) as f64).sqrt() as f32;
        let expected_rms = 0.5 / std::f32::consts::SQRT_2;
        assert!(
            (rms - expected_rms).abs() < 0.01,
            "expected RMS ~{expected_rms}, got {rms}"
        );

        let mut time_domain = vec![0.0f32; 512];
        assert!(graph.analyser_time_domain(analyser, &mut time_domain));
        let td_peak = time_domain.iter().fold(0.0f32, |acc, &v| acc.max(v.abs()));
        assert!((td_peak - 0.5).abs() < 0.02);

        let mut freq_bins = vec![0u8; 256];
        assert!(graph.analyser_byte_frequency(analyser, &mut freq_bins));
        let (peak_bin, peak_val) = freq_bins
            .iter()
            .enumerate()
            .max_by_key(|&(_, &v)| v)
            .map(|(idx, &v)| (idx, v))
            .unwrap();
        let expected_bin = ((1000.0_f64 * 512.0) / 48_000.0).round() as usize;
        assert!(
            peak_val > 150,
            "expected strong spectral peak at 1000 Hz, got {peak_val}"
        );
        assert!(
            peak_bin.abs_diff(expected_bin) <= 1,
            "expected FFT peak near bin {expected_bin} (+/- 1), got bin {peak_bin}"
        );

        // 2. BiquadFilter(Lowpass, cutoff = 300 Hz) strongly attenuates 4000 Hz sine.
        let mut lp_graph = AudioGraph::new(48_000.0);
        let hi_osc = lp_graph.create_oscillator();
        let lp_filter = lp_graph.create_biquad_filter();
        if let Some(AudioNodeKind::Oscillator {
            wave,
            frequency,
            start_time,
            ..
        }) = lp_graph.node_mut(hi_osc)
        {
            *wave = OscillatorType::Sine;
            frequency.value = 4000.0;
            *start_time = Some(0.0);
        }
        if let Some(AudioNodeKind::BiquadFilter {
            kind,
            frequency,
            q,
            ..
        }) = lp_graph.node_mut(lp_filter)
        {
            *kind = BiquadFilterType::Lowpass;
            frequency.value = 300.0;
            q.value = 0.7071;
        }
        assert!(lp_graph.connect(hi_osc, lp_filter));
        assert!(lp_graph.connect(lp_filter, AudioGraph::destination()));

        let mut steady_peak = 0.0f32;
        for q_idx in 0..16 {
            lp_graph.render_quantum(&mut out_l, &mut out_r);
            if q_idx >= 8 {
                for &v in &out_l {
                    steady_peak = steady_peak.max(v.abs());
                }
            }
        }
        assert!(
            steady_peak > 0.0 && steady_peak < 0.1,
            "expected strong lowpass attenuation (< 0.1) of 4000 Hz at 300 Hz cutoff, got {steady_peak}"
        );

        // 3. AudioBufferSourceNode playback and Gain linear ramp.
        let mut ramp_graph = AudioGraph::new(48_000.0);
        let buf_src = ramp_graph.create_buffer_source(vec![vec![1.0; 256]], 48_000.0);
        let ramp_gain = ramp_graph.create_gain();
        if let Some(AudioNodeKind::BufferSource {
            looping,
            start_time,
            ..
        }) = ramp_graph.node_mut(buf_src)
        {
            *looping = true;
            *start_time = Some(0.0);
        }
        if let Some(AudioNodeKind::Gain { gain: g }) = ramp_graph.node_mut(ramp_gain) {
            g.set_value_at_time(0.0, 0.0);
            g.linear_ramp_to_value_at_time(1.0, (RENDER_QUANTUM as f64) / 48_000.0);
        }
        assert!(ramp_graph.connect(buf_src, ramp_gain));
        assert!(ramp_graph.connect(ramp_gain, AudioGraph::destination()));

        ramp_graph.render_quantum(&mut out_l, &mut out_r);
        assert!(out_l[0].abs() < 1e-4, "expected ramp start ~0.0, got {}", out_l[0]);
        assert!(
            (out_l[64] - 0.5).abs() < 0.02,
            "expected ramp midpoint ~0.5, got {}",
            out_l[64]
        );
        let expected_end = (RENDER_QUANTUM - 1) as f32 / (RENDER_QUANTUM as f32);
        assert!(
            (out_l[RENDER_QUANTUM - 1] - expected_end).abs() < 0.02,
            "expected ramp end ~{expected_end}, got {}",
            out_l[RENDER_QUANTUM - 1]
        );

        ramp_graph.render_quantum(&mut out_l, &mut out_r);
        assert!(
            (out_l[0] - 1.0).abs() < 1e-4,
            "expected post-ramp steady gain 1.0, got {}",
            out_l[0]
        );

        // One-shot non-looping BufferSource reproduces exact samples then silence.
        let mut oneshot_graph = AudioGraph::new(48_000.0);
        let oneshot = oneshot_graph.create_buffer_source(vec![vec![0.25, 0.5, 0.75, 1.0]], 48_000.0);
        if let Some(AudioNodeKind::BufferSource { start_time, .. }) =
            oneshot_graph.node_mut(oneshot)
        {
            *start_time = Some(0.0);
        }
        assert!(oneshot_graph.connect(oneshot, AudioGraph::destination()));
        oneshot_graph.render_quantum(&mut out_l, &mut out_r);
        assert!((out_l[0] - 0.25).abs() < 1e-6);
        assert!((out_l[1] - 0.5).abs() < 1e-6);
        assert!((out_l[2] - 0.75).abs() < 1e-6);
        assert!((out_l[3] - 1.0).abs() < 1e-6);
        assert_eq!(out_l[4], 0.0);

        // 4. WebAudioEngine AudioContextState transitions and clean lifecycle shutdown.
        let mut engine = WebAudioEngine::new(Some(48_000.0));
        assert_eq!(
            engine.graph().lock().unwrap().state(),
            AudioContextState::Suspended
        );
        engine.resume().expect("resume should succeed");
        assert_eq!(
            engine.graph().lock().unwrap().state(),
            AudioContextState::Running
        );
        engine.suspend();
        assert_eq!(
            engine.graph().lock().unwrap().state(),
            AudioContextState::Suspended
        );
        engine.close();
        assert_eq!(
            engine.graph().lock().unwrap().state(),
            AudioContextState::Closed
        );
        assert!(engine.resume().is_err(), "closed AudioContext must reject resume");

        let t_closed = engine.graph().lock().unwrap().current_time();
        engine
            .graph()
            .lock()
            .unwrap()
            .render_quantum(&mut out_l, &mut out_r);
        assert_eq!(out_l, [0.0; RENDER_QUANTUM]);
        assert_eq!(engine.graph().lock().unwrap().current_time(), t_closed);
    }
}
