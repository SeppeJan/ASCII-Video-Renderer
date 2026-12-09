use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};
use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, OutputStreamHandle, Sink};

const VIDEO_PATH: &str = "badapplevideo.mp4";
const AUDIO_PATH: &str = "badAppleaudio.mp4";
const FONT_PATH: &str = "C:/Windows/Fonts/consola.ttf";

const COLS: usize = 180;
const CELL_W: usize = 6;
const CELL_H: usize = 10;
const FONT_SIZE: f32 = 10.0;
const COLOR_BOOST: f32 = 1.2;
const CHARS: &str = " .'`^\",:;Il!i><~+_-?][}{1)(|\\/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$";
const AUDIO_RATE: u32 = 44100;
const CONTROL_HEIGHT: usize = 112;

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

fn build_atlas(font: &fontdue::Font, font_size: f32) -> Vec<Vec<u8>> {
    let ascent = font.horizontal_line_metrics(font_size).unwrap().ascent;
    let baseline = ((CELL_H as f32 + ascent) / 2.0 - 1.0).round() as i32;

    let mut glyphs: Vec<(f32, Vec<u8>)> = CHARS
        .chars()
        .map(|ch| {
            let (metrics, bitmap) = font.rasterize(ch, font_size);
            let mut mask = vec![0u8; CELL_W * CELL_H];
            let top = baseline - metrics.height as i32 - metrics.ymin;
            for gy in 0..metrics.height {
                for gx in 0..metrics.width {
                    let x = metrics.xmin + gx as i32;
                    let y = top + gy as i32;
                    if x >= 0 && (x as usize) < CELL_W && y >= 0 && (y as usize) < CELL_H {
                        mask[y as usize * CELL_W + x as usize] = bitmap[gy * metrics.width + gx];
                    }
                }
            }
            let density = mask.iter().map(|&v| v as f32).sum::<f32>();
            (density, mask)
        })
        .collect();

    glyphs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    glyphs.into_iter().map(|(_, mask)| mask).collect()
}

fn render_frame(
    frame_bytes: &[u8],
    base_cols: usize,
    base_rows: usize,
    cols: usize,
    rows: usize,
    atlas: &[Vec<u8>],
    brightness: f32,
    contrast: f32,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let mut pixels = vec![0u8; width * height * 3];
    let glyph_count = atlas.len();

    for cy in 0..rows {
        for cx in 0..cols {
            let source_x = ((cx as f32 + 0.5) * base_cols as f32 / cols as f32) as usize;
            let source_y = ((cy as f32 + 0.5) * base_rows as f32 / rows as f32) as usize;
            let source_index =
                ((source_y.min(base_rows - 1) * base_cols + source_x.min(base_cols - 1)) * 3)
                    .min(frame_bytes.len().saturating_sub(3));
            let (r, g, b) = (
                frame_bytes[source_index] as f32,
                frame_bytes[source_index + 1] as f32,
                frame_bytes[source_index + 2] as f32,
            );
            let gray = 0.299 * r + 0.587 * g + 0.114 * b;
            let contrasted = ((gray - 127.5) * contrast + 127.5).clamp(0.0, 255.0);
            let glyph_index = ((contrasted * (glyph_count - 1) as f32) / 255.0) as usize;
            let mask = &atlas[glyph_index.min(glyph_count - 1)];
            let color = [
                (r * brightness).clamp(0.0, 255.0) as u8,
                (g * brightness).clamp(0.0, 255.0) as u8,
                (b * brightness).clamp(0.0, 255.0) as u8,
            ];

            let left = cx * width / cols;
            let right = (cx + 1) * width / cols;
            let top = cy * height / rows;
            let bottom = (cy + 1) * height / rows;
            for py in top..bottom {
                for px in left..right {
                    let mask_x = (px - left) * CELL_W / (right - left);
                    let mask_y = (py - top) * CELL_H / (bottom - top);
                    let coverage = mask[mask_y * CELL_W + mask_x] as u32;
                    let pixel_index = (py * width + px) * 3;
                    for channel in 0..3 {
                        pixels[pixel_index + channel] =
                            (color[channel] as u32 * coverage / 255) as u8;
                    }
                }
            }
        }
    }
    pixels
}

fn export_video(
    output_path: PathBuf,
    base_cols: usize,
    base_rows: usize,
    cols: usize,
    rows: usize,
    fps: f64,
    atlas: Vec<Vec<u8>>,
    brightness: f32,
    contrast: f32,
) -> Result<PathBuf, String> {
    let width = base_cols * CELL_W;
    let height = base_rows * CELL_H;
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
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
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
    let (mut decoder, mut decoder_stdout) = spawn_ffmpeg(base_cols, base_rows);
    let mut frame = vec![0u8; base_cols * base_rows * 3];

    loop {
        match decoder_stdout.read_exact(&mut frame) {
            Ok(()) => {
                let pixels = render_frame(
                    &frame, base_cols, base_rows, cols, rows, &atlas, brightness, contrast, width,
                    height,
                );
                if let Err(error) = encoder_stdin.write_all(&pixels) {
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
                if bitmap[gy * metrics.width + gx] < 64 {
                    continue;
                }
                let px = cursor_x + metrics.xmin + gx as i32;
                let py = top + gy as i32;
                if px >= 0 && py >= 0 {
                    let index = py as usize * width + px as usize;
                    if px < width as i32 && index < buffer.len() {
                        buffer[index] = color;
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
    draw_text(
        buffer,
        width,
        font,
        "Download MP4",
        151,
        panel_y + 18,
        0xffffff,
    );
    draw_text(
        buffer,
        width,
        font,
        export_status,
        278,
        panel_y + 18,
        0xd1d5db,
    );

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
        draw_text(
            buffer,
            width,
            font,
            &labels[index],
            x,
            panel_y + 53,
            0xe5e7eb,
        );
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

fn main() {
    let (vid_w, vid_h, fps) = probe_video();
    let max_rows = ((COLS as f64) * (vid_h as f64 / vid_w as f64) * (CELL_W as f64 / CELL_H as f64))
        .round()
        .max(1.0) as usize;
    let width = COLS * CELL_W;
    let video_height = max_rows * CELL_H;
    let height = video_height + CONTROL_HEIGHT;

    println!("Video: {vid_w}x{vid_h} @ {fps:.2} FPS, grid {COLS}x{max_rows}");

    let font_data = std::fs::read(FONT_PATH).expect("could not read font file");
    let font = fontdue::Font::from_bytes(font_data, fontdue::FontSettings::default()).unwrap();
    let mut font_size = FONT_SIZE;
    let mut atlas = build_atlas(&font, font_size);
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
        {
            if export_receiver.is_none() {
                let (sender, receiver) = mpsc::channel();
                export_receiver = Some(receiver);
                export_status = "Exporting...".to_string();
                let output_path = output_path_for(VIDEO_PATH);
                let export_atlas = atlas.clone();
                let export_cols = cols;
                let export_rows = ((export_cols as f64)
                    * (vid_h as f64 / vid_w as f64)
                    * (CELL_W as f64 / CELL_H as f64))
                    .round()
                    .max(1.0) as usize;
                let export_brightness = brightness;
                let export_contrast = contrast;
                thread::spawn(move || {
                    let result = export_video(
                        output_path,
                        COLS,
                        max_rows,
                        export_cols,
                        export_rows,
                        fps,
                        export_atlas,
                        export_brightness,
                        export_contrast,
                    );
                    let _ = sender.send(result);
                });
            }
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
                    0 => {
                        cols = (40.0 + value * (COLS as f32 - 40.0)).round() as usize;
                    }
                    1 => brightness = 0.5 + value * 1.5,
                    2 => contrast = 0.5 + value * 1.5,
                    _ => {
                        let new_size = (8.0 + value * 10.0).round();
                        if new_size != font_size {
                            font_size = new_size;
                            atlas = build_atlas(&font, font_size);
                        }
                    }
                }
            }
        }

        if paused {
            draw_controls(
                &mut buffer,
                width,
                video_height,
                &font,
                cols,
                COLS,
                brightness,
                contrast,
                font_size,
                paused,
                &export_status,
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

        let rows = ((cols as f64) * (vid_h as f64 / vid_w as f64) * (CELL_W as f64 / CELL_H as f64))
            .round()
            .max(1.0) as usize;
        let pixels = render_frame(
            &frame_bytes,
            COLS,
            max_rows,
            cols,
            rows,
            &atlas,
            brightness,
            contrast,
            width,
            video_height,
        );
        for (index, pixel) in buffer[..width * video_height].iter_mut().enumerate() {
            let offset = index * 3;
            *pixel = ((pixels[offset] as u32) << 16)
                | ((pixels[offset + 1] as u32) << 8)
                | pixels[offset + 2] as u32;
        }
        draw_controls(
            &mut buffer,
            width,
            video_height,
            &font,
            cols,
            COLS,
            brightness,
            contrast,
            font_size,
            paused,
            &export_status,
        );
        window.update_with_buffer(&buffer, width, height).unwrap();
    }

    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::{audio_source_path, output_path_for};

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

    use std::path::Path;
}
