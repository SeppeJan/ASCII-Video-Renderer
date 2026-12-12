use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};
use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, OutputStreamHandle, Sink};

const VIDEO_PATH: &str = "larping.mp4";
const AUDIO_PATH: &str = "audio.mp4";
const FONT_PATHS: [&str; 3] = [
    "C:/Windows/Fonts/consola.ttf",
    "C:/Windows/Fonts/lucon.ttf",
    "C:/Windows/Fonts/cour.ttf",
];

const COLS: usize = 180;
/// Preview cell size in pixels. The aspect ratio (6:10) matches a monospace font.
const CELL_W: usize = 6;
const CELL_H: usize = 10;
/// Font size (in preview pixels) at the default setting.
const FONT_SIZE: f32 = 10.0;
const COLOR_BOOST: f32 = 1.2;
const CHARS: &str = " .'`^\",:;Il!i><~+_-?][}{1)(|\\/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$";
const AUDIO_RATE: u32 = 44100;
const CONTROL_HEIGHT: usize = 112;

/// The exported video is rendered with cells this many times bigger than the
/// preview, so letters stay sharp when you zoom in. 2 = 1080p-ish, 3 = very sharp.
/// Must be a whole number (keeps the output size even, which H.264 needs).
const EXPORT_SCALE: usize = 2;
const EXPORT_CRF: &str = "14";

fn audio_source_path(video_path: &'static str, audio_path: &'static str) -> &'static str {
    if audio_path.is_empty() {
        video_path
    } else {
        audio_path
    }
}

fn probe_video() -> (usize, usize, f64) {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate",
            "-of",
            "csv=p=0",
            VIDEO_PATH,
        ])
        .output()
        .expect("ffprobe not found - install ffmpeg and add it to PATH");

    let text = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = text.trim().split(',').collect();
    let w: usize = parts[0].parse().expect("bad width");
    let h: usize = parts[1].parse().expect("bad height");
    let mut fr = parts[2].split('/');
    let num: f64 = fr.next().unwrap().parse().unwrap();
    let den: f64 = fr.next().map(|d| d.parse().unwrap()).unwrap_or(1.0);
    (w, h, num / den)
}

fn spawn_ffmpeg(cols: usize, rows: usize) -> (Child, ChildStdout) {
    let mut child = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            VIDEO_PATH,
            "-vf",
            &format!("scale={cols}:{rows}:flags=area"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("could not start ffmpeg");
    let stdout = child.stdout.take().unwrap();
    (child, stdout)
}

fn load_audio() -> Vec<i16> {
    let audio_path = audio_source_path(VIDEO_PATH, AUDIO_PATH);
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            audio_path,
            "-vn",
            "-f",
            "s16le",
            "-acodec",
            "pcm_s16le",
            "-ac",
            "2",
            "-ar",
            "44100",
            "-",
        ])
        .stderr(Stdio::null())
        .output();

    match out {
        Ok(o) if !o.stdout.is_empty() => o
            .stdout
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect(),
        _ => {
            eprintln!("Could not decode {audio_path}, playing without sound.");
            Vec::new()
        }
    }
}

fn start_audio(handle: &OutputStreamHandle, samples: &[i16]) -> Option<Sink> {
    if samples.is_empty() {
        return None;
    }
    let sink = Sink::try_new(handle).ok()?;
    sink.append(SamplesBuffer::new(2, AUDIO_RATE, samples.to_vec()));
    Some(sink)
}

fn load_font() -> fontdue::Font {
    for path in FONT_PATHS {
        if let Ok(data) = std::fs::read(path) {
            if let Ok(font) = fontdue::Font::from_bytes(data, fontdue::FontSettings::default()) {
                return font;
            }
        }
    }
    panic!("could not read any monospace font from {FONT_PATHS:?}");
}

fn rows_for(cols: usize, vid_w: usize, vid_h: usize) -> usize {
    ((cols as f64) * (vid_h as f64 / vid_w as f64) * (CELL_W as f64 / CELL_H as f64))
        .round()
        .max(1.0) as usize
}

struct Atlas {
    cell_w: usize,
    cell_h: usize,
    masks: Vec<Vec<u8>>,
}

/// Rasterizes every character straight at the size it will be drawn at, so no
/// stretching (= blur) is needed later. Glyphs are centred inside the cell.
fn build_atlas(font: &fontdue::Font, cell_w: usize, cell_h: usize, font_px: f32) -> Atlas {
    let metrics = font.horizontal_line_metrics(font_px).unwrap();
    let text_height = metrics.ascent - metrics.descent;
    let baseline = ((cell_h as f32 - text_height) / 2.0 + metrics.ascent).round() as i32;

    let mut glyphs: Vec<(f32, Vec<u8>)> = CHARS
        .chars()
        .map(|ch| {
            let (m, bitmap) = font.rasterize(ch, font_px);
            let mut mask = vec![0u8; cell_w * cell_h];
            let offset_x = ((cell_w as f32 - m.advance_width) / 2.0).round() as i32;
            let top = baseline - m.height as i32 - m.ymin;
            for gy in 0..m.height {
                for gx in 0..m.width {
                    let x = offset_x + m.xmin + gx as i32;
                    let y = top + gy as i32;
                    if x >= 0 && (x as usize) < cell_w && y >= 0 && (y as usize) < cell_h {
                        mask[y as usize * cell_w + x as usize] = bitmap[gy * m.width + gx];
                    }
                }
            }
            let density = mask.iter().map(|&v| v as f32).sum::<f32>();
            (density, mask)
        })
        .collect();

    glyphs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    Atlas {
        cell_w,
        cell_h,
        masks: glyphs.into_iter().map(|(_, mask)| mask).collect(),
    }
}


fn sample_cell(
    frame: &[u8],
    base_cols: usize,
    base_rows: usize,
    cols: usize,
    rows: usize,
    cx: usize,
    cy: usize,
) -> (f32, f32, f32) {
    let x0 = cx * base_cols / cols;
    let x1 = ((cx + 1) * base_cols / cols).clamp(x0 + 1, base_cols);
    let y0 = cy * base_rows / rows;
    let y1 = ((cy + 1) * base_rows / rows).clamp(y0 + 1, base_rows);

    let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y * base_cols + x) * 3;
            r += frame[i] as u32;
            g += frame[i + 1] as u32;
            b += frame[i + 2] as u32;
        }
    }
    let n = ((x1 - x0) * (y1 - y0)) as f32;
    (r as f32 / n, g as f32 / n, b as f32 / n)
}

/// Draws one frame of ASCII art into `out`
#[allow(clippy::too_many_arguments)]
fn render_frame(
    out: &mut [u32],
    width: usize,
    height: usize,
    frame: &[u8],
    base_cols: usize,
    base_rows: usize,
    cols: usize,
    rows: usize,
    atlas: &Atlas,
    brightness: f32,
    contrast: f32,
) {
    let glyph_count = atlas.masks.len();
    let (cw, ch) = (atlas.cell_w, atlas.cell_h);

    // Pixel -> glyph-bitmap lookup tables 
    let mut xmap = vec![0usize; width];
    for cx in 0..cols {
        let (left, right) = (cx * width / cols, (cx + 1) * width / cols);
        for px in left..right {
            xmap[px] = ((px - left) * cw / (right - left)).min(cw - 1);
        }
    }
    let mut ymap = vec![0usize; height];
    for cy in 0..rows {
        let (top, bottom) = (cy * height / rows, (cy + 1) * height / rows);
        for py in top..bottom {
            ymap[py] = ((py - top) * ch / (bottom - top)).min(ch - 1);
        }
    }

    for cy in 0..rows {
        let top = cy * height / rows;
        let bottom = (cy + 1) * height / rows;
        for cx in 0..cols {
            let left = cx * width / cols;
            let right = (cx + 1) * width / cols;

            let (r, g, b) = sample_cell(frame, base_cols, base_rows, cols, rows, cx, cy);
            let gray = 0.299 * r + 0.587 * g + 0.114 * b;
            let contrasted = ((gray - 127.5) * contrast + 127.5).clamp(0.0, 255.0);
            let glyph_index = ((contrasted * (glyph_count - 1) as f32) / 255.0).round() as usize;
            let mask = &atlas.masks[glyph_index.min(glyph_count - 1)];

            let cr = (r * brightness).clamp(0.0, 255.0) as u32;
            let cg = (g * brightness).clamp(0.0, 255.0) as u32;
            let cb = (b * brightness).clamp(0.0, 255.0) as u32;

            for py in top..bottom {
                let mask_row = &mask[ymap[py] * cw..(ymap[py] + 1) * cw];
                let out_row = &mut out[py * width..(py + 1) * width];
                for px in left..right {
                    let cov = mask_row[xmap[px]] as u32;
                    out_row[px] = ((cr * cov / 255) << 16) | ((cg * cov / 255) << 8) | (cb * cov / 255);
                }
            }
        }
    }
}


fn export_video(
    output_path: PathBuf,
    cols: usize,
    rows: usize,
    fps: f64,
    font: fontdue::Font,
    font_size: f32,
    brightness: f32,
    contrast: f32,
) -> Result<PathBuf, String> {
    let cell_w = CELL_W * EXPORT_SCALE;
    let cell_h = CELL_H * EXPORT_SCALE;
    let width = cols * cell_w;
    let height = rows * cell_h;
    let atlas = build_atlas(&font, cell_w, cell_h, font_size * EXPORT_SCALE as f32);

    let mut encoder = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "rawvideo",
            "-pixel_format",
            "rgb24",
            "-video_size",
            &format!("{width}x{height}"),
            "-framerate",
            &fps.to_string(),
            "-i",
            "pipe:0",
            "-i",
            audio_source_path(VIDEO_PATH, AUDIO_PATH),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0?",
            "-c:v",
            "libx264",
            "-preset",
            "medium",
            "-crf",
            EXPORT_CRF,
            "-tune",
            "animation",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-shortest",
            "-movflags",
            "+faststart",
        ])
        .arg(&output_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Could not start export: {error}"))?;

    let mut encoder_stdin = encoder
        .stdin
        .take()
        .ok_or_else(|| "Could not open FFmpeg input".to_string())?;
    let (mut decoder, mut decoder_stdout) = spawn_ffmpeg(cols, rows);
    let mut frame = vec![0u8; cols * rows * 3];
    let mut canvas = vec![0u32; width * height];
    let mut rgb = vec![0u8; width * height * 3];

    loop {
        match decoder_stdout.read_exact(&mut frame) {
            Ok(()) => {
                render_frame(
                    &mut canvas, width, height, &frame, cols, rows, cols, rows, &atlas,
                    brightness, contrast,
                );
                for (pixel, out) in canvas.iter().zip(rgb.chunks_exact_mut(3)) {
                    out[0] = (pixel >> 16) as u8;
                    out[1] = (pixel >> 8) as u8;
                    out[2] = *pixel as u8;
                }
                if let Err(error) = encoder_stdin.write_all(&rgb) {
                    let _ = decoder.kill();
                    let _ = decoder.wait();
                    let _ = encoder.kill();
                    let _ = encoder.wait();
                    return Err(format!("Could not write exported video: {error}"));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => {
                let _ = decoder.kill();
                let _ = decoder.wait();
                let _ = encoder.kill();
                let _ = encoder.wait();
                return Err(format!("Could not read source video: {error}"));
            }
        }
    }

    let decoder_status = decoder
        .wait()
        .map_err(|error| format!("Could not finish decoding source video: {error}"))?;
    if !decoder_status.success() {
        let _ = encoder.kill();
        let _ = encoder.wait();
        return Err("FFmpeg could not decode the source video".to_string());
    }
    drop(encoder_stdin);
    let output = encoder
        .wait_with_output()
        .map_err(|error| format!("Could not finish export: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "FFmpeg export failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output_path)
}

fn output_path_for(video_path: &str) -> PathBuf {
    let source = Path::new(video_path);
    let stem = source
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("video");
    source
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(format!("ascii-{stem}.mp4"))
}

fn fill_rect(
    buffer: &mut [u32],
    width: usize,
    x: usize,
    y: usize,
    rect_width: usize,
    rect_height: usize,
    color: u32,
) {
    for py in y..(y + rect_height) {
        for px in x..(x + rect_width) {
            if px < width && py * width + px < buffer.len() {
                buffer[py * width + px] = color;
            }
        }
    }
}

/// Mixes `fg` over `bg` by `alpha` 
fn blend(bg: u32, fg: u32, alpha: u32) -> u32 {
    let mix = |shift: u32| {
        let b = (bg >> shift) & 0xff;
        let f = (fg >> shift) & 0xff;
        (b * (255 - alpha) + f * alpha) / 255
    };
    (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

fn draw_text(
    buffer: &mut [u32],
    width: usize,
    font: &fontdue::Font,
    text: &str,
    x: usize,
    y: usize,
    color: u32,
) {
    let size = 14.0;
    let mut cursor_x = x as i32;
    for character in text.chars() {
        let (metrics, bitmap) = font.rasterize(character, size);
        let top = y as i32 + size as i32 - metrics.ymin - metrics.height as i32;
        for gy in 0..metrics.height {
            for gx in 0..metrics.width {
                let coverage = bitmap[gy * metrics.width + gx] as u32;
                if coverage == 0 {
                    continue;
                }
                let px = cursor_x + metrics.xmin + gx as i32;
                let py = top + gy as i32;
                if px >= 0 && py >= 0 && px < width as i32 {
                    let index = py as usize * width + px as usize;
                    if index < buffer.len() {
                        // Anti-aliased blend instead of hard on/off pixels.
                        buffer[index] = blend(buffer[index], color, coverage);
                    }
                }
            }
        }
        cursor_x += metrics.advance_width.round() as i32;
    }
}

fn draw_controls(
    buffer: &mut [u32],
    width: usize,
    video_height: usize,
    font: &fontdue::Font,
    cols: usize,
    max_cols: usize,
    brightness: f32,
    contrast: f32,
    font_size: f32,
    paused: bool,
    export_status: &str,
) {
    let panel_y = video_height;
    fill_rect(buffer, width, 0, panel_y, width, CONTROL_HEIGHT, 0x171b22);

    fill_rect(buffer, width, 16, panel_y + 10, 112, 32, 0x344055);
    draw_text(
        buffer,
        width,
        font,
        if paused {
            "Resume (Space)"
        } else {
            "Pause (Space)"
        },
        24,
        panel_y + 18,
        0xffffff,
    );
    fill_rect(buffer, width, 140, panel_y + 10, 120, 32, 0x276749);
    draw_text(buffer, width, font, "Download MP4", 151, panel_y + 18, 0xffffff);
    draw_text(buffer, width, font, export_status, 278, panel_y + 18, 0xd1d5db);

    let labels = [
        format!("Detail: {cols} cols"),
        format!("Brightness: {brightness:.1}x"),
        format!("Contrast: {contrast:.1}x"),
        format!("Font size: {font_size:.0}"),
    ];
    let values = [
        (cols as f32 - 40.0) / (max_cols as f32 - 40.0),
        (brightness - 0.5) / 1.5,
        (contrast - 0.5) / 1.5,
        (font_size - 8.0) / 10.0,
    ];
    let section_width = width / 4;
    for index in 0..4 {
        let x = 16 + index * section_width;
        let slider_width = section_width.saturating_sub(40);
        draw_text(buffer, width, font, &labels[index], x, panel_y + 53, 0xe5e7eb);
        fill_rect(buffer, width, x, panel_y + 81, slider_width, 6, 0x4b5563);
        let knob_x = x + (values[index].clamp(0.0, 1.0) * slider_width as f32) as usize;
        fill_rect(
            buffer,
            width,
            knob_x.saturating_sub(5),
            panel_y + 75,
            10,
            18,
            0x5eead4,
        );
    }
}

/// Whole-pixel cell size for the preview window at a given detail level.
fn preview_cell(width: usize, video_height: usize, cols: usize, rows: usize) -> (usize, usize) {
    (width.div_ceil(cols), video_height.div_ceil(rows))
}

fn main() {
    let (vid_w, vid_h, fps) = probe_video();
    let max_rows = rows_for(COLS, vid_w, vid_h);
    let width = COLS * CELL_W;
    let video_height = max_rows * CELL_H;
    let height = video_height + CONTROL_HEIGHT;

    println!("Video: {vid_w}x{vid_h} @ {fps:.2} FPS, grid {COLS}x{max_rows}");

    let font = load_font();
    let mut font_size = FONT_SIZE;
    let (cell_w, cell_h) = preview_cell(width, video_height, COLS, max_rows);
    let mut atlas_key = (cell_w, cell_h, font_size as i32);
    let mut atlas = build_atlas(&font, cell_w, cell_h, font_size * cell_h as f32 / CELL_H as f32);
    let (_stream, handle) = OutputStream::try_default().expect("no audio device");
    let audio = load_audio();
    let mut window = Window::new(
        "ASCII Video Renderer (ESC to quit)",
        width,
        height,
        WindowOptions::default(),
    )
    .unwrap();

    let mut buffer = vec![0u32; width * height];
    let mut frame_bytes = vec![0u8; COLS * max_rows * 3];
    let (mut child, mut stdout) = spawn_ffmpeg(COLS, max_rows);
    let mut sink = start_audio(&handle, &audio);
    let mut start = Instant::now();
    let mut paused_at = None;
    let mut paused = false;
    let mut frame_no: u64 = 0;
    let mut cols = COLS;
    let mut brightness = COLOR_BOOST;
    let mut contrast = 1.0;
    let mut previous_mouse_down = false;
    let mut export_receiver: Option<Receiver<Result<PathBuf, String>>> = None;
    let mut export_status = String::new();

    while window.is_open() && !window.is_key_down(Key::Escape) {
        if let Some(receiver) = &export_receiver {
            match receiver.try_recv() {
                Ok(Ok(path)) => {
                    export_status =
                        format!("Saved {}", path.file_name().unwrap().to_string_lossy());
                    export_receiver = None;
                }
                Ok(Err(error)) => {
                    export_status = error;
                    export_receiver = None;
                }
                Err(TryRecvError::Disconnected) => {
                    export_status = "Export stopped unexpectedly".to_string();
                    export_receiver = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        let mouse = window.get_mouse_pos(MouseMode::Clamp);
        let mouse_down = window.get_mouse_down(MouseButton::Left);
        let clicked = mouse_down && !previous_mouse_down;
        previous_mouse_down = mouse_down;
        let panel_y = video_height;

        if (clicked
            && mouse.map_or(false, |(x, y)| {
                x >= 16.0 && x < 128.0 && y >= panel_y as f32 + 10.0 && y < panel_y as f32 + 42.0
            }))
            || window.is_key_pressed(Key::Space, KeyRepeat::No)
        {
            paused = !paused;
            if paused {
                paused_at = Some(Instant::now());
                if let Some(audio_sink) = &sink {
                    audio_sink.pause();
                }
            } else {
                if let Some(paused_at) = paused_at.take() {
                    start += paused_at.elapsed();
                }
                if let Some(audio_sink) = &sink {
                    audio_sink.play();
                }
            }
        }

        if clicked
            && mouse.map_or(false, |(x, y)| {
                x >= 140.0 && x < 260.0 && y >= panel_y as f32 + 10.0 && y < panel_y as f32 + 42.0
            })
            && export_receiver.is_none()
        {
            let (sender, receiver) = mpsc::channel();
            export_receiver = Some(receiver);
            export_status = "Exporting...".to_string();
            let output_path = output_path_for(VIDEO_PATH);
            let export_font = font.clone();
            let export_cols = cols;
            let export_rows = rows_for(export_cols, vid_w, vid_h);
            let (export_font_size, export_brightness, export_contrast) =
                (font_size, brightness, contrast);
            thread::spawn(move || {
                let result = export_video(
                    output_path,
                    export_cols,
                    export_rows,
                    fps,
                    export_font,
                    export_font_size,
                    export_brightness,
                    export_contrast,
                );
                let _ = sender.send(result);
            });
        }

        if let Some((mouse_x, mouse_y)) = mouse {
            if mouse_down && mouse_y >= panel_y as f32 + 68.0 && mouse_y <= panel_y as f32 + 96.0 {
                let section_width = width / 4;
                let section = (mouse_x as usize / section_width).min(3);
                let x = 16 + section * section_width;
                let slider_width = section_width.saturating_sub(40).max(1);
                let value = ((mouse_x as usize).saturating_sub(x) as f32 / slider_width as f32)
                    .clamp(0.0, 1.0);
                match section {
                    0 => cols = (40.0 + value * (COLS as f32 - 40.0)).round() as usize,
                    1 => brightness = 0.5 + value * 1.5,
                    2 => contrast = 0.5 + value * 1.5,
                    _ => font_size = (8.0 + value * 10.0).round(),
                }
            }
        }

        if paused {
            draw_controls(
                &mut buffer, width, video_height, &font, cols, COLS, brightness, contrast,
                font_size, paused, &export_status,
            );
            window.update_with_buffer(&buffer, width, height).unwrap();
            thread::sleep(Duration::from_millis(10));
            continue;
        }

        let target = (start.elapsed().as_secs_f64() * fps) as u64;
        if frame_no > target {
            window.update();
            thread::sleep(Duration::from_millis(1));
            continue;
        }

        if stdout.read_exact(&mut frame_bytes).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            let (new_child, new_stdout) = spawn_ffmpeg(COLS, max_rows);
            child = new_child;
            stdout = new_stdout;
            sink = start_audio(&handle, &audio);
            start = Instant::now();
            frame_no = 0;
            continue;
        }
        frame_no += 1;
        if frame_no < target {
            continue;
        }

        let rows = rows_for(cols, vid_w, vid_h);

        // Re-rasterize glyphs only when the cell size or font size actually changed.
        let (cell_w, cell_h) = preview_cell(width, video_height, cols, rows);
        let key = (cell_w, cell_h, font_size as i32);
        if key != atlas_key {
            atlas = build_atlas(&font, cell_w, cell_h, font_size * cell_h as f32 / CELL_H as f32);
            atlas_key = key;
        }

        render_frame(
            &mut buffer[..width * video_height],
            width,
            video_height,
            &frame_bytes,
            COLS,
            max_rows,
            cols,
            rows,
            &atlas,
            brightness,
            contrast,
        );
        draw_controls(
            &mut buffer, width, video_height, &font, cols, COLS, brightness, contrast, font_size,
            paused, &export_status,
        );
        window.update_with_buffer(&buffer, width, height).unwrap();
    }

    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::{audio_source_path, blend, output_path_for, preview_cell, sample_cell};
    use std::path::Path;

    #[test]
    fn configured_audio_file_is_selected_when_set() {
        assert_eq!(
            audio_source_path("source-video.mp4", "separate-audio.mp4"),
            "separate-audio.mp4"
        );
    }

    #[test]
    fn video_is_audio_fallback_when_no_separate_file_is_set() {
        assert_eq!(
            audio_source_path("source-video.mp4", ""),
            "source-video.mp4"
        );
    }

    #[test]
    fn export_path_prefixes_source_filename() {
        assert_eq!(
            output_path_for("my-video.mov").file_name().unwrap(),
            "ascii-my-video.mp4"
        );
    }

    #[test]
    fn export_path_stays_beside_source() {
        let path = output_path_for(r"videos\my-video.mp4");
        assert_eq!(path.parent().unwrap(), Path::new(r"videos"));
    }

    #[test]
    fn sample_cell_averages_the_covered_pixels() {
        // 2x1 source (black, white) squeezed into one cell -> mid grey.
        let frame = [0u8, 0, 0, 255, 255, 255];
        let (r, g, b) = sample_cell(&frame, 2, 1, 1, 1, 0, 0);
        assert_eq!((r, g, b), (127.5, 127.5, 127.5));
    }

    #[test]
    fn sample_cell_is_identity_at_full_detail() {
        let frame = [10u8, 20, 30, 40, 50, 60];
        assert_eq!(sample_cell(&frame, 2, 1, 2, 1, 1, 0), (40.0, 50.0, 60.0));
    }

    #[test]
    fn blend_mixes_by_alpha() {
        assert_eq!(blend(0x000000, 0xffffff, 255), 0xffffff);
        assert_eq!(blend(0x102030, 0xffffff, 0), 0x102030);
    }

    #[test]
    fn preview_cell_covers_the_whole_window() {
        let (w, h) = preview_cell(1080, 810, 180, 81);
        assert_eq!((w, h), (6, 10));
        let (w, _) = preview_cell(1080, 810, 100, 45);
        assert!(w * 100 >= 1080);
    }
}