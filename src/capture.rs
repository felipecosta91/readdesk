//! Captura da tela e compressão apenas do que mudou.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use rayon::prelude::*;
use xcap::Monitor;

use crate::outbox::Outbox;
use crate::proto::{MonitorInfo, Msg, Patch, ScreenUpdate};

const TILE: usize = 64;
/// Retângulos de até 512x256: grandes o bastante para o JPEG render, pequenos
/// o bastante para comprimir em paralelo.
const MAX_RUN: usize = 8;
const MAX_ROWS: usize = 4;
const MAX_IN_FLIGHT: u32 = 2;
const FPS: u32 = 30;
/// Com a tela parada por este tempo, o que foi enviado em qualidade baixa é refeito.
const REFINE_AFTER: Duration = Duration::from_millis(250);

pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
struct Request {
    monitor: usize,
    view: (u32, u32),
}

#[derive(Clone)]
pub struct Capture {
    request: Arc<Mutex<Request>>,
    in_flight: Arc<Mutex<u32>>,
    stop: Arc<AtomicBool>,
}

/// Monitores com o principal primeiro.
pub fn monitors() -> Result<Vec<Monitor>> {
    let mut list = Monitor::all().context("não foi possível listar os monitores")?;
    list.sort_by_key(|m| !m.is_primary().unwrap_or(false));
    if list.is_empty() {
        return Err(anyhow!("nenhum monitor encontrado"));
    }
    Ok(list)
}

pub fn monitor_infos() -> Vec<MonitorInfo> {
    monitors()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, m)| MonitorInfo {
            name: m.friendly_name().or_else(|_| m.name()).unwrap_or_else(|_| format!("Monitor {}", i + 1)),
            width: m.width().unwrap_or(0),
            height: m.height().unwrap_or(0),
        })
        .collect()
}

/// Posição e tamanho do monitor no espaço de coordenadas do mouse.
pub fn monitor_bounds(index: usize) -> Option<(f64, f64, f64, f64)> {
    let list = monitors().ok()?;
    let m = list.get(index).or(list.first())?;
    // No X11 o xcap devolve unidades lógicas, mas o mouse usa pixels.
    let scale = if cfg!(target_os = "linux") { f64::from(m.scale_factor().unwrap_or(1.0)) } else { 1.0 };
    Some((
        f64::from(m.x().ok()?) * scale,
        f64::from(m.y().ok()?) * scale,
        f64::from(m.width().ok()?) * scale,
        f64::from(m.height().ok()?) * scale,
    ))
}

impl Capture {
    pub fn start(view: (u32, u32), out: Outbox) -> Self {
        let this = Self {
            request: Arc::new(Mutex::new(Request { monitor: 0, view })),
            in_flight: Default::default(),
            stop: Default::default(),
        };
        let worker = this.clone();
        std::thread::Builder::new()
            .name("capture".into())
            .spawn(move || worker.run(out))
            .expect("thread de captura");
        this
    }

    pub fn acknowledge(&self) {
        let mut n = self.in_flight.lock().unwrap();
        *n = n.saturating_sub(1);
    }

    pub fn set_view(&self, view: (u32, u32)) {
        self.request.lock().unwrap().view = view;
    }

    pub fn select_monitor(&self, monitor: usize) {
        self.request.lock().unwrap().monitor = monitor;
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn run(&self, out: Outbox) {
        let mut encoder = Encoder::default();
        let mut last_error = String::new();
        while !self.stopped() {
            match self.record(&mut encoder, &out) {
                Ok(()) => last_error.clear(),
                Err(e) => {
                    // Acontece ao trocar de resolução, no bloqueio de tela ou sem permissão.
                    let text = format!("{e:#}");
                    if text != last_error {
                        log::warn!("captura: {text}");
                        out.send(Msg::Notice(if crate::platform::permissions().screen {
                            format!("Não foi possível capturar a tela: {text}")
                        } else {
                            "Falta permitir a gravação de tela: abra o Redesk no outro aparelho e use o botão de permissão.".into()
                        }));
                        last_error = text;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
    }

    /// Grava um monitor até a sessão terminar ou outro monitor ser pedido.
    fn record(&self, encoder: &mut Encoder, out: &Outbox) -> Result<()> {
        let started = *self.request.lock().unwrap();
        let list = monitors()?;
        let monitor = list.get(started.monitor).unwrap_or(&list[0]);
        let logical = (monitor.width()?, monitor.height()?);
        let sharp = wants_native(started.view, logical);

        let (recorder, frames) = open_recorder(monitor, sharp)?;
        recorder.start().context("a gravação não iniciou")?;

        let mut pending: Option<Shot> = None;
        let mut last_change = Instant::now();
        let mut got_frame = false;
        let result = loop {
            if self.stopped() {
                break Ok(());
            }
            let request = *self.request.lock().unwrap();
            if request.monitor != started.monitor || wants_native(request.view, logical) != sharp {
                break Ok(());
            }
            let wait = Duration::from_millis(if pending.is_some() { 4 } else { 30 });
            match frames.recv_timeout(wait) {
                Ok(frame) => {
                    let frame = frames.try_iter().last().unwrap_or(frame);
                    got_frame = true;
                    pending = Some(Shot { width: frame.width, height: frame.height, rgba: frame.raw });
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // Tela parada desde o início: alguns sistemas só avisam mudanças.
                    if !got_frame && last_change.elapsed() > Duration::from_secs(1) {
                        got_frame = true;
                        let image = monitor.capture_image().context("sem imagem da tela")?;
                        pending = Some(Shot {
                            width: image.width(),
                            height: image.height(),
                            rgba: image.into_raw(),
                        });
                    }
                }
                Err(_) => break Err(anyhow!("a gravação da tela foi interrompida")),
            }
            if *self.in_flight.lock().unwrap() >= MAX_IN_FLIGHT {
                continue;
            }
            let update = if let Some(shot) = pending.take() {
                let update = encoder.encode(shot, request.view)?;
                if update.is_some() {
                    last_change = Instant::now();
                }
                update
            } else if last_change.elapsed() > REFINE_AFTER {
                encoder.refine()?
            } else {
                None
            };
            if let Some(update) = update {
                *self.in_flight.lock().unwrap() += 1;
                out.send(Msg::Screen(update));
            }
        };
        let _ = recorder.stop();
        result
    }
}

/// Em telas de alta densidade, só vale mandar todos os pixels se couberem lá.
fn wants_native(view: (u32, u32), logical: (u32, u32)) -> bool {
    view.0 > logical.0 + logical.0 / 8 && view.1 > logical.1 + logical.1 / 8
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn open_recorder(m: &Monitor, sharp: bool) -> Result<(xcap::VideoRecorder, xcap::FrameReceiver)> {
    let options = xcap::VideoRecorderOptions::default()
        .fps(FPS)
        .captures_cursor(false)
        .excludes_own_windows(false)
        .output_size(if sharp { xcap::OutputSize::Native } else { xcap::OutputSize::Logical });
    Ok(m.video_recorder_with_options(options)?)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn open_recorder(m: &Monitor, _sharp: bool) -> Result<(xcap::VideoRecorder, xcap::FrameReceiver)> {
    let _ = FPS;
    Ok(m.video_recorder()?)
}

/// Tamanho que cabe em `view` sem ampliar nem deformar.
pub fn fit(width: u32, height: u32, view: (u32, u32)) -> (u32, u32) {
    if width == 0 || height == 0 || view.0 == 0 || view.1 == 0 {
        return (width, height);
    }
    let scale = (f64::from(view.0) / f64::from(width)).min(f64::from(view.1) / f64::from(height));
    if scale > 0.97 {
        return (width, height);
    }
    let apply = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
    (apply(width), apply(height))
}

#[derive(Default)]
pub struct Encoder {
    width: usize,
    height: usize,
    current: Vec<u8>,
    /// Blocos enviados em qualidade baixa, à espera de refinamento.
    rough: Vec<bool>,
    resizer: fast_image_resize::Resizer,
}

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Encoder {
    pub fn encode(&mut self, shot: Shot, view: (u32, u32)) -> Result<Option<ScreenUpdate>> {
        if shot.rgba.len() != shot.width as usize * shot.height as usize * 4 || shot.rgba.is_empty() {
            return Err(anyhow!("imagem da tela inválida"));
        }
        let (w, h) = fit(shot.width, shot.height, view);
        let rgba = if (w, h) == (shot.width, shot.height) {
            shot.rgba
        } else {
            use fast_image_resize as fr;
            let src = fr::images::Image::from_vec_u8(shot.width, shot.height, shot.rgba, fr::PixelType::U8x4)?;
            let mut dst = fr::images::Image::new(w, h, fr::PixelType::U8x4);
            let options = fr::ResizeOptions::new()
                .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Hamming))
                .use_alpha(false);
            self.resizer.resize(&src, &mut dst, &options)?;
            dst.into_vec()
        };
        let (w, h) = (w as usize, h as usize);
        let (cols, rows) = (w.div_ceil(TILE), h.div_ceil(TILE));
        let dirty: Vec<bool> = if (w, h) != (self.width, self.height) {
            vec![true; cols * rows]
        } else {
            let old = &self.current;
            (0..cols * rows)
                .into_par_iter()
                .with_min_len(cols)
                .map(|i| tile_differs(old, &rgba, w, h, i % cols, i / cols))
                .collect()
        };
        (self.width, self.height, self.current) = (w, h, rgba);
        self.rough.resize(cols * rows, false);

        let changed = dirty.iter().filter(|d| **d).count();
        if changed == 0 {
            return Ok(None);
        }
        // Mudança pequena (digitar, menus) vai nítida; vídeo e rolagem vão leves.
        let small = changed * 5 <= dirty.len();
        for (rough, _) in self.rough.iter_mut().zip(&dirty).filter(|(_, d)| **d) {
            *rough = true;
        }
        self.compress(&dirty, if small { 82 } else { 68 }, small).map(Some)
    }

    pub fn refine(&mut self) -> Result<Option<ScreenUpdate>> {
        if !self.rough.iter().any(|r| *r) {
            return Ok(None);
        }
        let dirty = std::mem::take(&mut self.rough);
        self.rough = vec![false; dirty.len()];
        self.compress(&dirty, 93, true).map(Some)
    }

    fn compress(&self, dirty: &[bool], quality: u8, full_color: bool) -> Result<ScreenUpdate> {
        let patches = merge(dirty, self.width, self.height)
            .into_par_iter()
            .map(|r| {
                let mut pixels = Vec::with_capacity(r.w * r.h * 4);
                for y in r.y..r.y + r.h {
                    let start = (y * self.width + r.x) * 4;
                    pixels.extend_from_slice(&self.current[start..start + r.w * 4]);
                }
                let mut jpeg = Vec::with_capacity(r.w * r.h / 4);
                let mut enc = jpeg_encoder::Encoder::new(&mut jpeg, quality);
                enc.set_sampling_factor(if full_color {
                    jpeg_encoder::SamplingFactor::F_1_1
                } else {
                    jpeg_encoder::SamplingFactor::F_2_2
                });
                enc.encode(&pixels, r.w as u16, r.h as u16, jpeg_encoder::ColorType::Rgba)
                    .map_err(|e| anyhow!("jpeg: {e}"))?;
                Ok(Patch { x: r.x as u32, y: r.y as u32, jpeg })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(ScreenUpdate { width: self.width as u32, height: self.height as u32, patches })
    }
}

fn tile_differs(a: &[u8], b: &[u8], w: usize, h: usize, col: usize, row: usize) -> bool {
    let x = col * TILE;
    let len = TILE.min(w - x) * 4;
    (row * TILE..((row + 1) * TILE).min(h)).any(|y| {
        let start = (y * w + x) * 4;
        a[start..start + len] != b[start..start + len]
    })
}

fn merge(dirty: &[bool], width: usize, height: usize) -> Vec<Rect> {
    let cols = width.div_ceil(TILE);
    // (coluna, blocos de largura, linha, blocos de altura)
    let mut runs: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (row, line) in dirty.chunks(cols).enumerate() {
        let mut col = 0;
        while col < cols {
            if !line[col] {
                col += 1;
                continue;
            }
            let start = col;
            while col < cols && line[col] && col - start < MAX_RUN {
                col += 1;
            }
            let len = col - start;
            match runs.iter_mut().rev().find(|r| r.0 == start && r.1 == len && r.2 + r.3 == row && r.3 < MAX_ROWS) {
                Some(above) => above.3 += 1,
                None => runs.push((start, len, row, 1)),
            }
        }
    }
    runs.into_iter()
        .map(|(col, len, row, n)| Rect {
            x: col * TILE,
            y: row * TILE,
            w: (len * TILE).min(width - col * TILE),
            h: (n * TILE).min(height - row * TILE),
        })
        .collect()
}

/// Descomprime um retângulo para RGBA. Devolve largura, altura e pixels.
pub fn decode_patch(jpeg: &[u8]) -> Result<(usize, usize, Vec<u8>)> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(2048)
        .set_max_height(2048);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let pixels = decoder.decode().map_err(|e| anyhow!("jpeg: {e:?}"))?;
    let (w, h) = decoder.dimensions().context("jpeg sem tamanho")?;
    if pixels.len() != w * h * 4 {
        return Err(anyhow!("jpeg inconsistente"));
    }
    Ok((w, h, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(w: u32, h: u32) -> Shot {
        let rgba = (0..w * h).flat_map(|i| [(i % w / 8) as u8, (i / w / 8) as u8, 90, 255]).collect();
        Shot { width: w, height: h, rgba }
    }

    fn apply(canvas: &mut [u8], update: &ScreenUpdate) {
        for p in &update.patches {
            let (w, h, px) = decode_patch(&p.jpeg).unwrap();
            for y in 0..h {
                let at = ((p.y as usize + y) * update.width as usize + p.x as usize) * 4;
                canvas[at..at + w * 4].copy_from_slice(&px[y * w * 4..(y + 1) * w * 4]);
            }
        }
    }

    #[test]
    fn only_changes_are_sent_and_the_picture_is_rebuilt() {
        let (w, h) = (1001u32, 701u32);
        let mut enc = Encoder::default();
        let mut canvas = vec![0; (w * h * 4) as usize];
        apply(&mut canvas, &enc.encode(shot(w, h), (w, h)).unwrap().unwrap());
        assert!(enc.encode(shot(w, h), (w, h)).unwrap().is_none());

        let mut next = shot(w, h);
        let at = ((650 * w + 900) * 4) as usize;
        next.rgba[at..at + 3].copy_from_slice(&[255, 255, 255]);
        let expected = next.rgba.clone();
        let update = enc.encode(next, (w, h)).unwrap().unwrap();
        assert_eq!(update.patches.len(), 1);
        assert_eq!((update.patches[0].x, update.patches[0].y), (896, 640));
        apply(&mut canvas, &update);

        apply(&mut canvas, &enc.refine().unwrap().unwrap());
        assert!(enc.refine().unwrap().is_none());
        let error: u64 = canvas.iter().zip(&expected).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        assert!(error / (canvas.len() as u64) < 3);
    }

    #[test]
    fn different_resolutions_keep_the_aspect_ratio() {
        assert_eq!(fit(3840, 2160, (1920, 1080)), (1920, 1080));
        assert_eq!(fit(1920, 1080, (1280, 1024)), (1280, 720));
        assert_eq!(fit(1280, 720, (3840, 2160)), (1280, 720));
        assert_eq!(fit(1080, 1920, (1920, 1080)), (608, 1080));
        let mut enc = Encoder::default();
        let update = enc.encode(shot(1920, 1080), (1280, 1024)).unwrap().unwrap();
        assert_eq!((update.width, update.height), (1280, 720));
    }
}
