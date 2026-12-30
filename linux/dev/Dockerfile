# Build and test environment for the Linux app, usable from any host with Docker.
FROM rust:trixie
RUN rustup component add clippy rustfmt
RUN apt-get update && apt-get install -y --no-install-recommends \
      pkg-config libgtk-4-dev libgtk4-layer-shell-dev libxkbcommon-dev \
      imagemagick libmagickcore-7.q16-10-extra libheif-plugin-x265 heif-gdk-pixbuf webp-pixbuf-loader \
      tesseract-ocr tesseract-ocr-eng tesseract-ocr-deu \
      sway wl-clipboard wtype grim \
      xvfb xauth xclip xdotool \
      dbus dbus-x11 libgl1-mesa-dri fonts-dejavu-core fonts-noto-color-emoji adwaita-icon-theme \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_TARGET_DIR=/target GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1
