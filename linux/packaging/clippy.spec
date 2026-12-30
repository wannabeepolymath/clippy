Name: clippy-clipboard
Version: %{app_version}
Release: 1%{?dist}
Summary: Clipboard manager with searchable local history
License: MIT
URL: https://clippy-olive.vercel.app
Requires: gtk4 >= 4.12
Recommends: tesseract, tesseract-langpack-eng
%global debug_package %{nil}
%global source_date_epoch_from_changelog 0

%description
Clippy saves clipboard history on your computer.

%install
cd /src
sh linux/packaging/install "%{buildroot}" licenses/%{name}/LICENSE

%files
/usr/bin/clippy
/usr/share/applications/*.desktop
/usr/share/metainfo/*.xml
/usr/share/icons/hicolor/*/apps/*.png
%license /usr/share/licenses/%{name}/LICENSE
