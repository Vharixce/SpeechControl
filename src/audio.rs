//! Microfoon-opname: levert 16 kHz mono f32-samples aan via een kanaal.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender, unbounded};

pub const SAMPLE_RATE: u32 = 16_000;

pub struct Recorder {
    _stream: cpal::Stream,
    pub rx: Receiver<Vec<f32>>,
    resampler: Resampler,
}

impl Recorder {
    pub fn start(device_name: &str) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = pick_device(&host, device_name)
            .ok_or_else(|| "No microphone found".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("Cannot read microphone settings: {e}"))?;
        let channels = supported.channels() as usize;
        let rate = supported.sample_rate();
        let config = supported.config();
        let (tx, rx) = unbounded::<Vec<f32>>();

        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, config, channels, tx),
            cpal::SampleFormat::I16 => build::<i16>(&device, config, channels, tx),
            cpal::SampleFormat::I32 => build::<i32>(&device, config, channels, tx),
            cpal::SampleFormat::U16 => build::<u16>(&device, config, channels, tx),
            cpal::SampleFormat::U8 => build::<u8>(&device, config, channels, tx),
            other => return Err(format!("Unsupported audio format: {other:?}")),
        }?;
        stream.play().map_err(|e| format!("Cannot start recording: {e}"))?;
        Ok(Self { _stream: stream, rx, resampler: Resampler::new(rate, SAMPLE_RATE) })
    }

    /// Haal alle nieuwe audio op, omgezet naar 16 kHz mono.
    pub fn drain(&mut self) -> Vec<f32> {
        let mut out = Vec::new();
        while let Ok(chunk) = self.rx.try_recv() {
            self.resampler.process(&chunk, &mut out);
        }
        out
    }
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    tx: Sender<Vec<f32>>,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _| {
                // Naar mono mixen
                let mono: Vec<f32> = data
                    .chunks(channels.max(1))
                    .map(|frame| {
                        frame.iter().map(|s| <f32 as cpal::FromSample<T>>::from_sample_(*s)).sum::<f32>()
                            / frame.len() as f32
                    })
                    .collect();
                let _ = tx.send(mono);
            },
            |err| eprintln!("audio error: {err}"),
            None,
        )
        .map_err(|e| format!("Cannot open microphone: {e}"))
}

fn pick_device(host: &cpal::Host, name: &str) -> Option<cpal::Device> {
    if !name.is_empty() {
        if let Ok(devs) = host.input_devices() {
            for d in devs {
                if device_name(&d) == name {
                    return Some(d);
                }
            }
        }
    }
    host.default_input_device()
}

pub fn device_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| "?".into())
}

pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.input_devices().map(|ds| ds.map(|d| device_name(&d)).collect()).unwrap_or_default()
}

/// Eenvoudige resampler: middelt bij downsampling (werkt als laagdoorlaatfilter),
/// interpoleert lineair bij upsampling.
struct Resampler {
    step: f64, // aantal input-samples per output-sample
    pos: f64,  // positie van het volgende output-sample t.o.v. het begin van `buf`
    buf: Vec<f32>,
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        Self { step: from as f64 / to as f64, pos: 0.0, buf: Vec::new() }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        if (self.step - 1.0).abs() < 1e-9 {
            out.append(&mut self.buf);
            return;
        }
        if self.step > 1.0 {
            loop {
                let start = self.pos.floor() as usize;
                let end = (self.pos + self.step).floor() as usize;
                if end > self.buf.len() || end <= start {
                    break;
                }
                let slice = &self.buf[start..end];
                out.push(slice.iter().sum::<f32>() / slice.len() as f32);
                self.pos += self.step;
            }
        } else {
            loop {
                let i = self.pos.floor() as usize;
                if i + 1 >= self.buf.len() {
                    break;
                }
                let frac = (self.pos - i as f64) as f32;
                out.push(self.buf[i] * (1.0 - frac) + self.buf[i + 1] * frac);
                self.pos += self.step;
            }
        }
        let consumed = (self.pos.floor() as usize).min(self.buf.len());
        self.buf.drain(..consumed);
        self.pos -= consumed as f64;
    }
}

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

pub fn to_pcm16(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn to_wav(samples: &[f32]) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(Vec::with_capacity(samples.len() * 2 + 44));
    {
        let mut w = hound::WavWriter::new(&mut cursor, spec).expect("wav");
        for s in samples {
            let _ = w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16);
        }
        let _ = w.finalize();
    }
    cursor.into_inner()
}
