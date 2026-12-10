{ pkgs, lib, osConfig, ... }:
let
  devCfg = osConfig.axiom.dev;
in
{
  config = lib.mkIf devCfg.enable {
    # home-manager evaluates its own pkgs, so the system-level allowUnfree doesn't apply
    nixpkgs.config.allowUnfree = true;

    home.packages = with pkgs.jetbrains; [ gateway ]
      ++ lib.optionals devCfg.java [ idea ]
      ++ lib.optionals devCfg.rust [ rust-rover ]
      ++ lib.optionals devCfg.web  [ webstorm ];
  };
}
