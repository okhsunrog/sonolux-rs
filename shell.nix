{
  pkgs ? import (builtins.getFlake "nixpkgs").outPath { },
}:
let
  libraries = with pkgs; [
    alsa-lib
    libGL
    libxkbcommon
    pipewire
    udev
    vulkan-loader
    wayland
  ];
in
# Rust itself comes from rustup, which honours the pinned rust-toolchain.toml files.
pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    pkg-config
    rustPlatform.bindgenHook
  ];
  buildInputs = libraries;
  shellHook = ''
    export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath libraries}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  '';
}
