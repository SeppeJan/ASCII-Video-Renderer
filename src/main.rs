///How to use:



use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use minifb::{Key, Window, WindowOptions};
use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, OutputStreamHandle, Sink};

// --- Configuration ---
const VIDEO_PATH: &str = "video.mp4"; //path to the video
const AUDIO_PATH: &str = "sound.mp4"; // path to the sound
const FONT_PATH: &str = "C:/Windows/Fonts/consola.ttf";

const COLS: usize = 240; // more columns = more detail

const CELL_W: usize = 5; //size of the window
const CELL_H: usize = 9;

const FONT_SIZE: f32 = 9.0; 

const COLOR_BOOST: f32 = 1.3;
const CHARS: &str =
    " .'`^\",:;Il!i><~+_-?][}{1)(|\\/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$"; //list of charachters that you wanna use 

fn probe_video() -> (usize, usize, f64) {
    let out = Command::new("ffprobe")
        .args([
            "-v", "error", "-select_streams", "v:0",
            "-show_entries", "stream=width,height,r_frame_rate",
            "-of", "csv=p=0", VIDEO_PATH,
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
            "-v", "error", "-i", VIDEO_PATH,
            "-vf", &format!("scale={}:{}:flags=area", cols, rows),
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("could not start ffmpeg");
    let stdout = child.stdout.take().unwrap();
    (child, stdout)
}

const AUDIO_RATE: u32 = 44100;

fn load_audio() -> Vec<i16> {
    let out = Command::new("ffmpeg")
        .args([
            "-v", "error", "-i", AUDIO_PATH, "-vn",
            "-f", "s16le", "-acodec", "pcm_s16le",
            "-ac", "2", "-ar", "44100", "-",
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
            eprintln!("Could not decode {AUDIO_PATH}, playing without sound.");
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

fn build_atlas() -> Vec<Vec<u8>> {
    let data = std::fs::read(FONT_PATH).expect("could not read font file");
    let font = fontdue::Font::from_bytes(data, fontdue::FontSettings::default()).unwrap();
    let ascent = font.horizontal_line_metrics(FONT_SIZE).unwrap().ascent;
    let baseline = ((CELL_H as f32 + ascent) / 2.0 - 1.0).round() as i32;

    let mut glyphs: Vec<(f32, Vec<u8>)> = CHARS
        .chars()
        .map(|ch| {
            let (m, bitmap) = font.rasterize(ch, FONT_SIZE);
            let mut mask = vec![0u8; CELL_W * CELL_H];
            let top = baseline - m.height as i32 - m.ymin;
            for gy in 0..m.height {
                for gx in 0..m.width {
                    let x = m.xmin + gx as i32;
                    let y = top + gy as i32;
                    if x >= 0 && (x as usize) < CELL_W && y >= 0 && (y as usize) < CELL_H {
                        mask[y as usize * CELL_W + x as usize] = bitmap[gy * m.width + gx];
                    }
                }
            }
            let density = mask.iter().map(|&v| v as f32).sum::<f32>();
            (density, mask)
        })
        .collect();

    glyphs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    glyphs.into_iter().map(|(_, m)| m).collect()
}

fn main() {
    let (vid_w, vid_h, fps) = probe_video();
    let rows = ((COLS as f64) * (vid_h as f64 / vid_w as f64)
        * (CELL_W as f64 / CELL_H as f64))
        .round()
        .max(1.0) as usize;

    println!("Video: {vid_w}x{vid_h} @ {fps:.2} FPS, grid {COLS}x{rows}");

    let width = COLS * CELL_W;
    let height = rows * CELL_H;

    let atlas = build_atlas();
    let n = atlas.len();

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
    let mut frame_bytes = vec![0u8; COLS * rows * 3];

    let (mut child, mut stdout) = spawn_ffmpeg(COLS, rows);
    let mut _sink = start_audio(&handle, &audio);
    let mut start = Instant::now();
    let mut frame_no: u64 = 0;

    while window.is_open() && !window.is_key_down(Key::Escape) {
        let target = (start.elapsed().as_secs_f64() * fps) as u64;

        
        if frame_no > target {
            window.update(); 
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }

        if stdout.read_exact(&mut frame_bytes).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            let (c, s) = spawn_ffmpeg(COLS, rows);
            child = c;
            stdout = s;
            _sink = start_audio(&handle, &audio); 
            start = Instant::now();
            frame_no = 0;
            continue;
        }
        frame_no += 1;

        if frame_no < target {
            continue;
        }
        for cy in 0..rows {
            for cx in 0..COLS {
                let i = (cy * COLS + cx) * 3;
                let (r, g, b) = (
                    frame_bytes[i] as f32,
                    frame_bytes[i + 1] as f32,
                    frame_bytes[i + 2] as f32,
                );
                let gray = 0.299 * r + 0.587 * g + 0.114 * b;
                let idx = ((gray * (n - 1) as f32) / 255.0) as usize;
                let mask = &atlas[idx.min(n - 1)];

                let r = (r * COLOR_BOOST).min(255.0) as u32;
                let g = (g * COLOR_BOOST).min(255.0) as u32;
                let b = (b * COLOR_BOOST).min(255.0) as u32;

                for py in 0..CELL_H {
                    let row_start = (cy * CELL_H + py) * width + cx * CELL_W;
                    for px in 0..CELL_W {
                        let m = mask[py * CELL_W + px] as u32;
                        buffer[row_start + px] =
                            ((r * m / 255) << 16) | ((g * m / 255) << 8) | (b * m / 255);
                    }
                }
            }
        }

        window.update_with_buffer(&buffer, width, height).unwrap();
    }

    let _ = child.kill();
}