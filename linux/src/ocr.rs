use gtk::gdk_pixbuf::{prelude::PixbufLoaderExt, PixbufLoader};
use rustix::{
    event::{poll, PollFd, PollFlags},
    fs::{fcntl_getfl, fcntl_setfl, OFlags},
    io::{read, write, Errno},
};
use std::{
    cell::Cell,
    os::fd::AsFd,
    path::Path,
    process::{Child, Command, Stdio},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

pub(super) fn tesseract() -> &'static Path {
    tesseract_path(Path::new("/.flatpak-info").is_file())
}

fn tesseract_path(flatpak: bool) -> &'static Path {
    if flatpak {
        Path::new("/app/bin/tesseract")
    } else {
        Path::new("/usr/bin/tesseract")
    }
}

/// Called on the OCR worker. Missing Tesseract or language data just skips this image.
pub(super) fn recognize(kind: &str, data: &[u8]) -> Option<String> {
    let image = raster(kind, data, 16 * 1024 * 1024, 24_000_000)?;
    run(
        &mut Command::new(tesseract()),
        &image,
        Duration::from_secs(10),
    )
}

fn raster(kind: &str, data: &[u8], max_bytes: usize, max_pixels: i64) -> Option<Vec<u8>> {
    // Some decoders accept a truncated image once the pixel rows are complete.
    if data.len() > max_bytes
        || !clippy_core::IMAGE_TYPES.contains(&kind)
        || kind == "image/png"
            && (!data.starts_with(b"\x89PNG\r\n\x1a\n")
                || !data.ends_with(b"\0\0\0\0IEND\xae\x42\x60\x82"))
    {
        return None;
    }

    let loader = PixbufLoader::with_mime_type(kind).ok()?;
    let allowed = Rc::new(Cell::new(false));
    let accept = allowed.clone();
    loader.connect_size_prepared(move |loader, width, height| {
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > max_pixels {
            loader.set_size(0, 0);
            return;
        }
        accept.set(true);
    });
    let written = loader.write(data);
    written.and(loader.close()).ok()?;
    if !allowed.get() {
        return None;
    }
    // Give Tesseract a single raster, never the original clipboard container.
    let pixels = loader.pixbuf()?;
    if i64::from(pixels.width()) * i64::from(pixels.height()) > max_pixels {
        return None;
    }
    pixels.save_to_bufferv("png", &[]).ok()
}

fn run(command: &mut Command, input: &[u8], timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .args(["stdin", "stdout", "-l", "eng"])
        .env_clear()
        .env("OMP_THREAD_LIMIT", "1")
        .env("OMP_NUM_THREADS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let result = exchange(&mut child, input, deadline);
    if result.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn nonblocking(pipe: &impl AsFd) -> Option<()> {
    fcntl_setfl(pipe, fcntl_getfl(pipe).ok()? | OFlags::NONBLOCK).ok()
}

fn exchange(child: &mut Child, mut input: &[u8], deadline: Instant) -> Option<String> {
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take()?;
    nonblocking(stdin.as_ref()?)?;
    nonblocking(&stdout)?;
    let mut output = [0; 16 * 1024 + 1];
    let mut used = 0;

    // Drain stdout even while feeding stdin. Neither pipe can hold up the deadline.
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())?
            .try_into()
            .ok()?;
        let mut fds = vec![PollFd::new(&stdout, PollFlags::IN)];
        if let Some(pipe) = &stdin {
            fds.push(PollFd::new(pipe, PollFlags::OUT));
        }
        match poll(&mut fds, Some(&remaining)) {
            Err(Errno::INTR) => continue,
            Err(_) | Ok(0) => return None,
            Ok(_) => {}
        }
        if !fds[0].revents().is_empty() {
            match read(&stdout, &mut output[used..]) {
                Ok(0) => break,
                Ok(n) => used += n,
                Err(Errno::AGAIN | Errno::INTR) => continue,
                Err(_) => return None,
            }
            if used == output.len() {
                return None;
            }
        }
        if let Some(pipe) = &stdin {
            if fds[1].revents().is_empty() {
                continue;
            }
            match write(pipe, input) {
                Ok(0) => return None,
                Ok(n) => input = &input[n..],
                Err(Errno::AGAIN | Errno::INTR) => continue,
                Err(_) => return None,
            }
            if input.is_empty() {
                stdin = None;
            }
        }
    }

    // EOF can precede exit. Only accept text after a complete, successful run.
    if !input.is_empty() {
        return None;
    }
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if let Some(status) = child.try_wait().ok()? {
            let text = std::str::from_utf8(&output[..used]).ok()?.trim();
            return (status.success() && !text.is_empty()).then(|| text.to_owned());
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests;
