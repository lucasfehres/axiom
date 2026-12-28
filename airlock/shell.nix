let
  nixpkgs = fetchTarball "https://github.com/NixOS/nixpkgs/tarball/nixos-25.11";
  pkgs = import nixpkgs {
    config = { };
    overlays = [ ];
  };
in

# separate from ../shell.nix, as this one needs a compiler
pkgs.mkShell {
  packages = with pkgs; [
    cargo
    clippy
    just
    rustc
    rustfmt
    yubikey-manager
  ];

  # smart card access, part of macOS itself
  nativeBuildInputs = pkgs.lib.optionals pkgs.stdenv.isLinux [ pkgs.pkg-config ];
  buildInputs = pkgs.lib.optionals pkgs.stdenv.isLinux [ pkgs.pcsclite ];
}
