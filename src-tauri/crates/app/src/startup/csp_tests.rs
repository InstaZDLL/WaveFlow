//! The webview's content security policy as each platform's build merges
//! it: `tauri.conf.json`, then the platform file next to it (what
//! `generate_context!` compiles in under plain `cargo`), then the
//! `--config` overlays `scripts/tauri.mjs` passes the CLI, which reach
//! the compile as `TAURI_CONFIG`.
//!
//! On Linux `media-src` must never name the asset protocol: Tauri's
//! GStreamer plugin reads any file an `asset://` media URL names, past the
//! asset scope, and the policy is the check WebKit makes before it hands
//! the URL to GStreamer. See the CSP section of
//! `docs/architecture/invariants.md`.

use std::path::Path;

use serde_json::Value;
use tauri::utils::config::parse::read_from;
use tauri::utils::platform::Target;

const WRAPPER: &str = include_str!("../../../../../scripts/tauri.mjs");
const BASE_OVERLAY: &str = "src-tauri/crates/app/tauri.conf.json";
const LINUX_OVERLAY: &str = "src-tauri/crates/app/tauri.linux.conf.json";

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn merged(target: Target) -> Value {
    read_from(target, crate_dir()).expect("config parses").0
}

fn overlay(name: &str) -> Value {
    let file = Path::new(name).file_name().expect("a file name");
    let raw = std::fs::read_to_string(crate_dir().join(file)).expect("overlay readable");
    serde_json::from_str(&raw).expect("overlay is JSON")
}

/// JSON Merge Patch (RFC 7396), which the CLI applies for each overlay.
fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Default::default());
    }
    let target = target.as_object_mut().expect("just made an object");
    for (key, value) in patch {
        if value.is_null() {
            target.remove(key);
        } else {
            merge_patch(target.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

fn directive(config: &Value, name: &str) -> Vec<String> {
    config["app"]["security"]["csp"][name]
        .as_array()
        .unwrap_or_else(|| panic!("{name} is a list"))
        .iter()
        .map(|source| source.as_str().expect("a source is a string").to_owned())
        .collect()
}

/// Whether a source lets the asset protocol in, under either of its names:
/// the `asset:` scheme (WebKit's `asset://localhost`) in any spelling, or
/// the `asset.localhost` host WebView2 serves it on.
fn names_asset_protocol(sources: &[String]) -> bool {
    sources.iter().any(|source| {
        let source = source.to_ascii_lowercase();
        let host = source.split_once("://").map_or("", |(_, rest)| rest);
        source.starts_with("asset:") || host.starts_with("asset.localhost")
    })
}

#[test]
fn every_spelling_of_the_asset_protocol_is_caught() {
    for source in [
        "asset:",
        "asset://localhost",
        "asset://*",
        "ASSET:",
        "http://asset.localhost",
        "https://asset.localhost:443",
    ] {
        assert!(names_asset_protocol(&[source.to_owned()]), "{source}");
    }
    for source in [
        "'self'",
        "https:",
        "http:",
        "http://127.0.0.1:8080",
        "data:",
    ] {
        assert!(!names_asset_protocol(&[source.to_owned()]), "{source}");
    }
}

#[test]
fn linux_media_src_never_names_the_asset_protocol() {
    // What `cargo build` compiles in for Linux.
    let compiled = merged(Target::Linux);
    // What `bun run tauri build` hands the bundler and, through
    // `TAURI_CONFIG`, the compile: the wrapper's overlays on top.
    let mut cli = compiled.clone();
    for name in [BASE_OVERLAY, LINUX_OVERLAY] {
        merge_patch(&mut cli, &overlay(name));
    }
    for config in [&compiled, &cli] {
        let media = directive(config, "media-src");
        assert!(media.contains(&"'self'".to_owned()), "{media:?}");
        assert!(
            !names_asset_protocol(&media),
            "media-src on Linux: {media:?}"
        );
    }
    // Covers still load through the asset protocol on Linux.
    assert!(names_asset_protocol(&directive(&cli, "img-src")));
}

#[test]
fn the_wrapper_passes_the_linux_file_after_the_base() {
    // Without it, the base overlay puts `asset:` back into `media-src`.
    let base = WRAPPER
        .find(&format!("\"{BASE_OVERLAY}\""))
        .expect("the wrapper names the base config");
    let linux = WRAPPER
        .find(&format!("\"{LINUX_OVERLAY}\""))
        .expect("the wrapper names the Linux config");
    assert!(base < linux);
    let args_base = WRAPPER
        .find("\n        CONFIG_PATH,")
        .expect("base overlay in the args");
    let args_linux = WRAPPER
        .find("PLATFORM_CONFIG_PATH ? [\"--config\", PLATFORM_CONFIG_PATH]")
        .expect("Linux overlay in the args");
    assert!(args_base < args_linux, "the Linux overlay must come last");
}

#[test]
fn only_media_src_differs_on_linux() {
    // WebView2 and WKWebView play a cached clip over the asset protocol
    // (`usePlayableVideo`), so they keep it; everything else is shared.
    let linux = merged(Target::Linux);
    for target in [Target::Windows, Target::MacOS] {
        let other = merged(target);
        assert!(names_asset_protocol(&directive(&other, "media-src")));
        let mut linux_csp = linux["app"]["security"]["csp"].clone();
        let mut other_csp = other["app"]["security"]["csp"].clone();
        linux_csp.as_object_mut().unwrap().remove("media-src");
        other_csp.as_object_mut().unwrap().remove("media-src");
        assert_eq!(linux_csp, other_csp);
    }
}

/// The policy this test binary was compiled with: under plain `cargo`, the
/// base and the platform file; under the CLI, `TAURI_CONFIG` on top, so
/// running this with the value a build chain hands the compile checks
/// that chain.
#[cfg(target_os = "linux")]
#[test]
fn the_compiled_in_policy_names_no_asset_media() {
    let context = crate::context();
    let policy = context
        .config()
        .app
        .security
        .csp
        .as_ref()
        .expect("the app has a policy")
        .to_string();
    let media = policy
        .split(';')
        .map(str::trim)
        .find(|directive| directive.starts_with("media-src "))
        .unwrap_or_else(|| panic!("no media-src in {policy}"));
    let sources: Vec<String> = media
        .split_whitespace()
        .skip(1)
        .map(str::to_owned)
        .collect();
    assert!(!names_asset_protocol(&sources), "compiled in: {media}");
}
