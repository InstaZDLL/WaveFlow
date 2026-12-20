#[cfg(target_os = "linux")]
use super::local::is_plain_absolute;
use super::{range_response, video_mime};
use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use std::path::Path;

#[cfg(target_os = "linux")]
#[test]
fn only_plain_absolute_paths_are_accepted() {
    assert!(is_plain_absolute(Path::new("/home/a/canvas/x.mp4")));
    assert!(!is_plain_absolute(Path::new("/home/a/../../etc/x.mp4")));
    assert!(!is_plain_absolute(Path::new("relative/x.mp4")));
}

#[test]
fn only_video_containers_are_served() {
    assert_eq!(video_mime(Path::new("/a/clip.MP4")), Some("video/mp4"));
    assert_eq!(
        video_mime(Path::new("/a/clip.mov")),
        Some("video/quicktime")
    );
    assert_eq!(video_mime(Path::new("/a/clip.webm")), Some("video/webm"));
    assert_eq!(
        video_mime(Path::new("/a/clip.MKV")),
        Some("video/x-matroska")
    );
    assert_eq!(video_mime(Path::new("/a/cover.jpg")), None);
    assert_eq!(video_mime(Path::new("/a/noext")), None);
}

/// Without it the webview refuses to load a clip the visualizer reads the
/// sound of (#1259), full or by range.
#[test]
fn the_page_may_read_what_is_served() {
    for status in [StatusCode::OK, StatusCode::PARTIAL_CONTENT] {
        let answer = range_response(status, "video/mp4", (0, 4, 8), Body::empty());
        assert_eq!(
            answer.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&HeaderValue::from_static("*"))
        );
    }
}
