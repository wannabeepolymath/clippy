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
    run(
        &mut fake(script),
        Some(("eng", &png)),
        Duration::from_secs(3),
    )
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
        Some(("eng", b"image")),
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
    let text = run(&mut helper, Some(("eng", &input)), Duration::from_secs(3)).unwrap();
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
        assert!(run(
            &mut fake(script),
            Some(("eng", &input)),
            Duration::from_millis(150)
        )
        .is_none());
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}

#[test]
fn matches_installed_models_in_preference_order_and_keeps_english() {
    let installed =
        "List of available languages in /app/share/tessdata/ (5):\ndeu\neng\nfra\nhin\nspa";
    assert_eq!(
        select_languages(&["xx", "hi_IN.UTF-8", "hi", "fr_CA", "C"], installed).as_deref(),
        Some("hin+fra+eng")
    );
    assert_eq!(
        select_languages(&["de_DE", "es-MX", "fr"], installed).as_deref(),
        Some("deu+spa+eng")
    );
    assert_eq!(select_languages(&["C"], installed).as_deref(), Some("eng"));
}

#[test]
fn respects_script_and_region_before_glib_base_language_fallbacks() {
    let installed = "chi_sim\nchi_tra\njpn\nkor\nrus\nsrp\nsrp_latn";
    for (locale, expected) in [
        ("zh_TW.UTF-8", "chi_tra"),
        ("zh-Hant", "chi_tra"),
        ("zh_HK", "chi_tra"),
        ("zh_CN", "chi_sim"),
        ("ja_JP", "jpn"),
        ("ko", "kor"),
        ("ru_RU", "rus"),
        ("sr_RS.UTF-8@latin", "srp_latn"),
    ] {
        let base = locale.split(['_', '-']).next().unwrap();
        assert_eq!(
            select_languages(&[locale, base], installed).as_deref(),
            Some(expected),
            "{locale}"
        );
    }
}

#[test]
fn only_known_installed_models_can_be_selected_even_as_a_last_resort() {
    assert_eq!(select_languages(&["C"], "osd\nfra").as_deref(), Some("fra"));
    assert_eq!(
        select_languages(&["fr", "ru"], "rus\nspa").as_deref(),
        Some("rus")
    );
    assert_eq!(
        select_languages(&["../fra", "hi+eng"], "osd\n../fra\nhin+eng\nscript/Latin"),
        None
    );
    assert_eq!(select_languages(&["fr"], "deu\nspa"), None);
}

#[test]
fn discovers_privately_without_an_image_and_sends_selected_models() {
    let mut list = fake(
        r#"
        test "$*" = "--list-langs" || exit 1
        test -z "$CLIPPY_TEST_PARENT" || exit 2
        test "$OMP_THREAD_LIMIT" = 1 || exit 3
        test "$(/usr/bin/wc -c)" -eq 0 || exit 4
        printf 'eng\nhin\n'
    "#,
    );
    let installed = run(&mut list, None, Duration::from_secs(3)).unwrap();
    let languages = select_languages(&["hi_IN"], &installed).unwrap();
    let mut ocr = fake(
        r#"
        test "$*" = "stdin stdout -l hin+eng" || exit 1
        /bin/cat
    "#,
    );
    assert_eq!(
        run(
            &mut ocr,
            Some((&languages, b"sample")),
            Duration::from_secs(3)
        )
        .as_deref(),
        Some("sample")
    );
}

#[test]
fn discovery_rejects_partial_oversized_and_stalled_output() {
    for script in [
        "printf eng; exit 1",
        "printf '%016385d' 0",
        "exec /bin/sleep 5",
    ] {
        let start = Instant::now();
        assert!(run(&mut fake(script), None, Duration::from_millis(150)).is_none());
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}

#[test]
fn failed_discovery_is_retried_and_success_is_cached() {
    let cache = std::sync::OnceLock::new();
    assert_eq!(cached_languages(&cache, || None), None);
    assert_eq!(
        cached_languages(&cache, || Some("deu+eng".into())),
        Some("deu+eng")
    );
    assert_eq!(
        cached_languages(&cache, || panic!("unexpected discovery")),
        Some("deu+eng")
    );
}
