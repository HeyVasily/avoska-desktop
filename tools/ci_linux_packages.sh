#!/bin/sh
# Packages for the build and for the end-to-end tests on Ubuntu 24.04.
set -eu
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
    libfontconfig1-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libxcb1-dev libwayland-dev pkg-config \
    xvfb openbox xdotool x11-utils xclip imagemagick zenity \
    labwc wlrctl wlr-randr wtype wl-clipboard grim \
    dbus at-spi2-core python3-gi gir1.2-atspi-2.0 gir1.2-glib-2.0 python3-psutil python3-pil fonts-dejavu-core \
    libglib2.0-bin desktop-file-utils
