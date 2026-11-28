# ASCII Video Renderer

A real-time ASCII video renderer written in Rust. Converts video frames into full-color ASCII art using customizable character density, with synchronized audio playback.

## Features

- Real-time video-to-ASCII rendering
- Full RGB color output
- Customizable resolution and character density
- Synchronized audio playback
- Adjustable font and character set

## Requirements

- [Rust](https://www.rust-lang.org/tools/install)
- [FFmpeg](https://ffmpeg.org/) (including `ffprobe`)
- A TrueType font (`.ttf`)

## Usage

1. Clone the repository:

   ```bash
   git clone https://github.com/SeppeJan/ASCII-Video-Renderer.git
    cd ASCII-Video-Renderer
   ```

2. Place your video and audio files in the project directory.

3. Configure the file paths and rendering settings in `src/main.rs`:

   ```rust
   const VIDEO_PATH: &str = "video.mp4";
   const AUDIO_PATH: &str = "sound.mp4";
   const FONT_PATH: &str = "C:/Windows/Fonts/consola.ttf";
   ```

4. Run the program:

   ```bash
   cargo run --release
   ```

Press `ESC` to close the renderer.

## Configuration

You can customize the renderer directly in the source code:

| Setting | Description |
|---|---|
| `COLS` | Horizontal ASCII resolution |
| `CELL_W` | Character cell width |
| `CELL_H` | Character cell height |
| `FONT_SIZE` | Font size |
| `COLOR_BOOST` | RGB brightness multiplier |
| `CHARS` | Characters used for rendering |

## License

This project is licensed under the [MIT License](LICENSE).