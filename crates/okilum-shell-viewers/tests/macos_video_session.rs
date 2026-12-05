// AVPlayer publishes item readiness on the main queue. A harness-free test
// lets the Mac run loop service that queue while the playback worker runs.
fn main() {
    #[cfg(target_os = "macos")]
    okilum_shell_viewers::reader_media::check_macos_paused_video_start()
        .expect("a paused AVFoundation session must show the first frame");
}
