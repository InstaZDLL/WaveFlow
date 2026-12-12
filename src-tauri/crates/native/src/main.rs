//! WaveFlow Studio, rendered by GPUI without a WebView.

mod assets;
mod audio;
mod imported_smart;
mod library;
mod localization;
mod lyrics_storage;
mod online;
mod playlists;
mod profile_export;
mod profile_migration;
mod profiles;
mod shell;
mod theme;
mod ui;

use std::{path::PathBuf, time::Duration};

use gpui::{
    px, size, App, AppContext as _, Bounds, QuitMode, TaskExt, TitlebarOptions, WindowBounds,
    WindowOptions,
};
use gpui_platform::application;
use library::Settings;
use shell::{LibraryTab, Panel, Shell, ViewId};

#[derive(Default)]
struct Options {
    library: Option<PathBuf>,
    state: Option<String>,
    light: bool,
}

fn options() -> anyhow::Result<Options> {
    let mut options = Options::default();
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--library") => {
                let path = PathBuf::from(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("--library requires a directory"))?,
                );
                let path = path.canonicalize()?;
                anyhow::ensure!(path.is_dir(), "Not a directory: {}", path.display());
                options.library = Some(path);
            }
            Some("--reference") => {
                options.state = Some(
                    args.next()
                        .and_then(|s| s.into_string().ok())
                        .ok_or_else(|| anyhow::anyhow!("--reference requires a state"))?,
                );
            }
            Some("--light") => options.light = true,
            Some("--help" | "-h") => {
                println!("WaveFlow Native\n\n  --library DIR         Open a folder without changing saved settings\n  --reference STATE    Open a benchmark state (requires --library)\n  --light              Start in light mode");
                std::process::exit(0);
            }
            _ => anyhow::bail!("Unknown option: {}", arg.to_string_lossy()),
        }
    }
    anyhow::ensure!(
        options.state.is_none() || options.library.is_some(),
        "--reference requires --library"
    );
    if let Some(state) = options.state.as_deref() {
        anyhow::ensure!(
            matches!(
                state
                    .trim_start_matches("light-")
                    .trim_start_matches("idle-"),
                "home"
                    | "home-scroll"
                    | "albums"
                    | "tracks"
                    | "artists"
                    | "genres"
                    | "years"
                    | "folders"
                    | "liked"
                    | "album"
                    | "albums-queue"
                    | "home-lyrics"
                    | "immersive"
                    | "immersive-queue"
                    | "settings"
                    | "mini-player"
                    | "web-radio"
                    | "release-radar"
                    | "extensions"
                    | "playlist"
            ),
            "Unknown reference state: {state}"
        );
    }
    Ok(options)
}

fn main() -> anyhow::Result<()> {
    let options = options()?;
    let mut settings = if let Some(path) = options.library {
        Settings {
            folders: vec![path],
            transient: true,
            ..Settings::default()
        }
    } else {
        Settings::load()
    };
    if options.light
        || options
            .state
            .as_deref()
            .is_some_and(|s| s.starts_with("light-"))
    {
        settings.theme = "default".into();
    }
    application()
        .with_assets(assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            let client_chrome = cfg!(target_os = "linux") && options.state.is_none();
            let bounds = Bounds::centered(None, size(px(1440.0), px(900.0)), cx);
            let handle = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("WaveFlow".into()),
                        ..Default::default()
                    }),
                    window_decorations: client_chrome.then_some(gpui::WindowDecorations::Client),
                    app_id: Some("waveflow-native".into()),
                    window_min_size: Some(size(px(1000.0), px(650.0))),
                    ..Default::default()
                },
                move |window, cx| {
                    let family = assets::ui_family(cx);
                    let reference = options.state;
                    cx.new(|cx| mount_shell(window, settings, family, client_chrome, reference, cx))
                },
            );
            handle.detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}

pub(crate) fn mount_shell(
    window: &mut gpui::Window,
    settings: Settings,
    family: gpui::SharedString,
    client_chrome: bool,
    reference: Option<String>,
    cx: &mut gpui::Context<Shell>,
) -> Shell {
    let mut shell = Shell::new(settings, family, cx);
    shell.main_window = window.window_handle().downcast();
    shell.client_chrome = client_chrome;
    shell.focus.focus(window, cx);
    shell.load_installed_extensions();
    shell.load_library(reference, cx);
    cx.spawn(async move |this, cx| {
        let mut interval = Duration::from_millis(100);
        loop {
            cx.background_executor().timer(interval).await;
            let Ok(next) = this.update(cx, |shell, cx| {
                shell.tick(cx);
                shell.tick_interval()
            }) else {
                break;
            };
            interval = next;
        }
    })
    .detach();
    shell
}

fn reference_view(state: &str) -> (ViewId, Option<Panel>) {
    let tab = match state {
        "idle-albums" | "light-albums" | "albums" | "albums-queue" => Some(LibraryTab::Albums),
        "tracks" | "light-tracks" => Some(LibraryTab::Tracks),
        "artists" => Some(LibraryTab::Artists),
        "genres" => Some(LibraryTab::Genres),
        "years" => Some(LibraryTab::Years),
        "folders" => Some(LibraryTab::Folders),
        _ => None,
    };
    let view = tab.map(ViewId::Library).unwrap_or(match state {
        "liked" => ViewId::Liked,
        "album" => ViewId::Album(0),
        "settings" => ViewId::Settings,
        "web-radio" => ViewId::WebRadio,
        "release-radar" => ViewId::ReleaseRadar,
        "extensions" => ViewId::Extensions,
        "playlist" => ViewId::Playlist(1),
        _ => ViewId::Home,
    });
    (
        view,
        match state {
            "albums-queue" => Some(Panel::Queue),
            "home-lyrics" | "light-home" | "light-albums" | "light-tracks" => Some(Panel::Lyrics),
            _ => None,
        },
    )
}
