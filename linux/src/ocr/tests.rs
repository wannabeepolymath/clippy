use super::*;
use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use std::{
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn selects_only_the_packaged_or_native_tesseract() {
    assert_eq!(
        tesseract_path(true),
        std::path::Path::new("/app/bin/tesseract")
    );
    assert_eq!(
        tesseract_path(false),
        std::path::Path::new("/usr/bin/tesseract")
    );
}

fn image() -> Pixbuf {
    let pixels = Pixbuf::new(Colorspace::Rgb, true, 8, 3, 2).unwrap();
    pixels.fill(0x123456ff);
    pixels
}

#[test]
fn sends_only_the_decoded_pixels_at_both_limits() {
    let pixels = image();
    let png = pixels
        .save_to_bufferv("png", &[("tEXt::Comment", "omit me")])
        .unwrap();
    let clean = raster("image/png", &png, png.len(), 6).unwrap();
    assert!(!clean.windows(7).any(|w| w == b"omit me"));
    let decoded = Pixbuf::from_read(std::io::Cursor::new(clean)).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (3, 2));
    assert_eq!(decoded.read_pixel_bytes(), pixels.read_pixel_bytes());
    assert!(raster("image/png", &png, png.len() - 1, 6).is_none());
    assert!(raster("image/png", &png, png.len(), 5).is_none());
}

#[test]
fn uses_the_advertised_format_and_skips_damaged_pngs() {
    let pixels = image();
    let bmp = pixels.save_to_bufferv("bmp", &[]).unwrap();
    let mut png = pixels.save_to_bufferv("png", &[]).unwrap();
    assert!(raster("image/png", &bmp, 4096, 6).is_none());
    assert!(raster("image/bmp", &bmp, 4096, 6).is_some());
    assert!(raster("image/bmp", &bmp, 4096, 5).is_none());
    assert!(raster("image/svg+xml", b"<svg/>", 4096, 6).is_none());
    assert!(raster("image/png", &png[..png.len() - 12], 4096, 6).is_none());
    png[24] = 0; // invalid bit depth
    assert!(raster("image/png", &png, 4096, 6).is_none());
}

// Only tests use a shell. A static script takes the place of Tesseract.
fn fake(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script, "fake-ocr"])
        .env("CLIPPY_TEST_PARENT", "private");
    cmd
}

fn output(script: &str) -> Option<String> {
    let png = image().save_to_bufferv("png", &[]).unwrap();
    run(&mut fake(script), &png, Duration::from_secs(3))
}

#[test]
fn runs_english_ocr_with_private_environment_and_preserves_lines() {
    let result = output(
        r#"
        test "$*" = "stdin stdout -l eng" || exit 1
        test "$OMP_THREAD_LIMIT" = 1 || exit 2
        test -z "$CLIPPY_TEST_PARENT" || exit 3
        test "$(/usr/bin/wc -c)" -gt 0 || exit 4
        printf 'First line\nDeuxième ligne\n'
    "#,
    );
    assert_eq!(result.as_deref(), Some("First line\nDeuxième ligne"));
}

#[test]
fn skips_missing_failed_blank_and_non_utf8_results() {
    assert!(run(
        &mut Command::new("/dev/null/missing"),
        b"image",
        Duration::from_secs(1)
    )
    .is_none());
    for script in [
        "printf partial; exit 1",
        "exit 0",
        "printf '  \\n'",
        "printf '\\377'",
    ] {
        assert!(output(script).is_none());
    }
}

#[test]
fn limits_raw_output_even_when_the_helper_writes_first() {
    let input = vec![0; 2 * 1024 * 1024];
    let mut helper = fake("printf '%016384d' 0; /bin/cat >/dev/null");
    let text = run(&mut helper, &input, Duration::from_secs(3)).unwrap();
    assert_eq!(text.len(), 16 * 1024);
    assert!(output("printf '%016384d\\n' 0").is_none());
}

#[test]
fn deadline_covers_blocked_input_output_and_exit_after_eof() {
    let input = vec![0; 2 * 1024 * 1024];
    for script in [
        "exec /bin/sleep 5",
        "/bin/cat >/dev/null; exec /bin/sleep 5",
        "/bin/cat >/dev/null; printf partial; exec 1>&-; exec /bin/sleep 5",
    ] {
        let start = Instant::now();
        assert!(run(&mut fake(script), &input, Duration::from_millis(150)).is_none());
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
