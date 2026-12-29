FROM rust:1.100-slim-trixie AS rust
FROM debian:13 AS deb
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates gcc libc6-dev dpkg-dev pkg-config libgtk-4-dev libgtk4-layer-shell-dev libxkbcommon-dev
COPY --from=rust /usr/local/ /usr/local/
ENV RUSTUP_HOME=/usr/local/rustup PATH=/usr/local/cargo/bin:$PATH

FROM ubuntu:24.04 AS noble
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates cargo-1.97 gcc libc6-dev dpkg-dev pkg-config libgtk-4-dev libxkbcommon-dev
ENV PATH=/usr/lib/rust-1.97/bin:$PATH

FROM fedora:45 AS rpm
RUN dnf install -y --setopt=install_weak_deps=False \
    cargo gcc rpm-build pkgconf-pkg-config gtk4-devel gtk4-layer-shell-devel libxkbcommon-devel

FROM archlinux:latest AS arch
RUN pacman --disable-sandbox -Syu --noconfirm --needed base-devel rust gtk4 gtk4-layer-shell libxkbcommon \
    && useradd -m builder
