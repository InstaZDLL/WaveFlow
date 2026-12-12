//! Local, silent video rendering probe. Requires `ffmpeg` on PATH.
//!
//! cargo run --locked --manifest-path src-tauri/Cargo.toml -p waveflow-native --example video_probe -- /path/to/clip.mp4
//!
//! For a repeatable seek check, use an eight-second fixture with a red first
//! half and a blue second half. Play from the start, then use Seek to 4 s.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context as _};
use gpui::{
    div, img, prelude::*, px, rgb, size, App, Bounds, Context, QuitMode, RenderImage, Task,
    TaskExt, TitlebarOptions, Window, WindowBounds, WindowOptions,
};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;
const FPS: u32 = 15;
const FRAME_BYTES: usize = WIDTH as usize * HEIGHT as usize * 4;
const FILTER: &str = "fps=15,scale=640:360:force_original_aspect_ratio=decrease,pad=640:360:(ow-iw)/2:(oh-ih)/2,setsar=1";

struct Frame {
    number: u32,
    pixels: Vec<u8>,
}

struct Decode {
    child: Child,
    frames: mpsc::Receiver<Frame>,
    started_at: Instant,
}

impl Decode {
    fn start(clip: &Path, seek_seconds: u32) -> anyhow::Result<Self> {
        let mut child = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                "file,pipe",
            ])
            .args(["-ss", &seek_seconds.to_string(), "-re", "-i"])
            .arg(clip)
            .args([
                "-map", "0:v:0", "-an", "-sn", "-dn", "-t", "12", "-vf", FILTER,
            ])
            .args([
                "-threads", "1", "-c:v", "rawvideo", "-pix_fmt", "bgra", "-f", "rawvideo", "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("Start FFmpeg")?;
        let stdout = child.stdout.take().expect("FFmpeg stdout is piped");
        let (sender, frames) = mpsc::sync_channel(1);
        let decoder = Self {
            child,
            frames,
            started_at: Instant::now(),
        };
        thread::Builder::new()
            .name("video-probe-decode".into())
            .spawn(move || read_frames(stdout, sender))
            .context("Start frame reader")?;
        Ok(decoder)
    }
}

impl Drop for Decode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_frames(mut stdout: impl Read, sender: mpsc::SyncSender<Frame>) -> io::Result<()> {
    for number in 0.. {
        let mut pixels = vec![0; FRAME_BYTES];
        match stdout.read_exact(&mut pixels) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error),
        }
        if let Err(mpsc::TrySendError::Disconnected(_)) = sender.try_send(Frame { number, pixels })
        {
            return Ok(());
        }
    }
    Ok(())
}

struct Probe {
    clip: PathBuf,
    decoder: Option<Decode>,
    poll: Option<Task<()>>,
    picture: Option<Arc<RenderImage>>,
    seek_seconds: u32,
    status: String,
}

impl Probe {
    fn start(&mut self, seek_seconds: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.poll = None;
        self.decoder = None;
        if let Some(picture) = self.picture.take() {
            cx.drop_image(picture, Some(window));
        }
        self.seek_seconds = seek_seconds;
        match Decode::start(&self.clip, seek_seconds) {
            Ok(decoder) => {
                self.decoder = Some(decoder);
                self.status = format!("Reading at {seek_seconds} s…");
                self.poll = Some(cx.spawn_in(window, async move |view, cx| {
                    let executor = cx.background_executor().clone();
                    loop {
                        executor.timer(Duration::from_millis(16)).await;
                        let active = view.update_in(cx, |view, window, cx| {
                            view.update_frame(window, cx);
                            view.decoder.is_some()
                        });
                        if !matches!(active, Ok(true)) {
                            break;
                        }
                    }
                }));
            }
            Err(error) => self.status = format!("{error:#}"),
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.poll = None;
        self.decoder = None;
        self.status = "Stopped".into();
        cx.notify();
    }

    fn update_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(decoder) = self.decoder.as_mut() else {
            return;
        };
        if decoder.started_at.elapsed() > Duration::from_secs(20) {
            self.status = "FFmpeg timed out".into();
            self.decoder = None;
            cx.notify();
            return;
        }
        match decoder.frames.try_recv() {
            Ok(frame) => {
                let pixels = image::RgbaImage::from_raw(WIDTH, HEIGHT, frame.pixels)
                    .expect("FFmpeg frame has exactly four bytes per pixel");
                let picture = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
                if let Some(previous) = self.picture.replace(picture) {
                    cx.drop_image(previous, Some(window));
                }
                let seconds =
                    f64::from(self.seek_seconds) + f64::from(frame.number) / f64::from(FPS);
                self.status = format!("{seconds:.2} s");
                cx.notify();
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let result = decoder.child.try_wait();
                if matches!(result, Ok(None)) {
                    return;
                }
                self.status = match result {
                    Ok(Some(status)) if status.success() && self.picture.is_some() => {
                        "Finished".into()
                    }
                    _ => "FFmpeg stopped without a complete video".into(),
                };
                self.decoder = None;
                cx.notify();
            }
            Err(mpsc::TryRecvError::Empty) => (),
        }
    }
}

fn button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(0x292c32))
        .cursor_pointer()
        .child(label)
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .bg(rgb(0x141519))
            .text_color(rgb(0xf1f3f5))
            .child(
                div()
                    .w(px(WIDTH as f32))
                    .h(px(HEIGHT as f32))
                    .bg(rgb(0x090a0c))
                    .children(self.picture.clone().map(|picture| img(picture).size_full())),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        button("play", "Play from start")
                            .on_click(cx.listener(|view, _, window, cx| view.start(0, window, cx))),
                    )
                    .child(
                        button("seek", "Seek to 4 s")
                            .on_click(cx.listener(|view, _, window, cx| view.start(4, window, cx))),
                    )
                    .child(
                        button("stop", "Stop")
                            .on_click(cx.listener(|view, _, _, cx| view.stop(cx))),
                    )
                    .child(div().min_w(px(82.)).child(self.status.clone())),
            )
    }
}

fn main() -> anyhow::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or_else(|| anyhow!("Usage: video_probe CLIP"))?;
    let clip = PathBuf::from(path)
        .canonicalize()
        .context("Open local clip")?;
    anyhow::ensure!(clip.is_file(), "The clip must be a local file");

    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(700.), px(450.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("WaveFlow Video Probe".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                move |_, cx| {
                    cx.new(|_| Probe {
                        clip,
                        decoder: None,
                        poll: None,
                        picture: None,
                        seek_seconds: 0,
                        status: "Ready".into(),
                    })
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}
