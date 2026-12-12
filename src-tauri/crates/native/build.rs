//! Two build-time pieces of the native app: the icons, embedded, and the
//! link name of the X11 backend's keyboard library.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    embed_icons();
    link_xkbcommon_x11();
}

/// Every SVG under `assets/icons/` becomes a constant of its own in the
/// `icons` module — `icons::HOUSE` is `"icons/house.svg"` — and a file the
/// app's [`gpui::AssetSource`] answers, so the binary carries them.
///
/// They are the icons the Tauri build's page draws, taken from its markup
/// by `scripts/native-reference/icons.py`.
fn embed_icons() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let directory = manifest.join("assets/icons");
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&directory)
        .expect("assets/icons exists")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "svg"))
        .collect();
    paths.sort();

    let constant = |path: &Path| -> String {
        path.file_stem()
            .unwrap()
            .to_string_lossy()
            .replace(['-', '.'], "_")
            .to_uppercase()
    };
    let mut code =
        String::from("/// The icon files, as the asset source names them.\npub mod icons {\n");
    for path in &paths {
        code.push_str(&format!(
            "    pub const {}: &str = \"icons/{}\";\n",
            constant(path),
            path.file_name().unwrap().to_string_lossy()
        ));
    }
    code.push_str("}\n\n/// Every icon and its markup.\npub const FILES: &[(&str, &[u8])] = &[\n");
    for path in &paths {
        code.push_str(&format!(
            "    (icons::{}, include_bytes!({:?})),\n",
            constant(path),
            path
        ));
    }
    code.push_str("];\n");

    std::fs::write(
        Path::new(&std::env::var("OUT_DIR").unwrap()).join("icons.rs"),
        code,
    )
    .expect("write icons.rs");
}

#[cfg(target_os = "linux")]
const LIBRARY: &str = "xkbcommon-x11";
#[cfg(target_os = "linux")]
const DIRECTORIES: &[&str] = &[
    "/usr/lib64",
    "/usr/lib",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
];

/// `gpui_platform`'s `x11` feature links `-lxkbcommon-x11`, by that name.
/// Fedora ships `libxkbcommon-x11` as `libxkbcommon-x11.so.0` alone: no
/// unversioned `libxkbcommon-x11.so`, and no `-devel` package carries one
/// (`dnf provides libxkbcommon-x11.so` is empty on 44), so the link fails on
/// a machine that runs the library fine.
///
/// The link name is only how the linker finds the soname to record. When it
/// is missing and the runtime library is there, the name is provided in the
/// build directory; the binary records the same `libxkbcommon-x11.so.0` as
/// it would have through the system's own link.
#[cfg(target_os = "linux")]
fn link_xkbcommon_x11() {
    let vars = |name: &str| std::env::var(name).unwrap_or_default();
    // Only a build for the machine it runs on links the machine's libraries.
    if vars("CARGO_CFG_TARGET_OS") != "linux" || vars("TARGET") != vars("HOST") {
        return;
    }
    let out_dir = PathBuf::from(vars("OUT_DIR"));
    for directory in DIRECTORIES {
        let dir = Path::new(directory);
        if dir.join(format!("lib{LIBRARY}.so")).exists() {
            // The host carries the link name itself.
            return;
        }
        let runtime = dir.join(format!("lib{LIBRARY}.so.0"));
        if !runtime.exists() {
            continue;
        }
        let link = out_dir.join(format!("lib{LIBRARY}.so"));
        match std::os::unix::fs::symlink(&runtime, &link) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => panic!(
                "cannot link {} as {}: {err}",
                runtime.display(),
                link.display()
            ),
        }
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        return;
    }
}

#[cfg(not(target_os = "linux"))]
fn link_xkbcommon_x11() {}
