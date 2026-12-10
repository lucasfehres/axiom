{ symlinkJoin, makeWrapper, nur }:

# Two fixes on top of the NUR package:
# - Helium runs in an FHS sandbox with an older glibc, so a leaked nixpkgs
#   LD_LIBRARY_PATH (e.g. from the claude-code wrapper) crashes it on startup.
# - Chromium opens every DRM render node on startup, which resumes a
#   runtime-suspended NVIDIA dGPU (~2.4 s) on every launch and URL handoff to
#   the running instance. NVIDIA nodes are masked in the sandbox, but only when
#   another GPU is present to render on.
let
  maskNvidiaNodes = ''
    gpu_mask_args=()
    nvidia_nodes=()
    other_gpu=0
    for node in /sys/class/drm/card[0-9] /sys/class/drm/card[0-9][0-9] /sys/class/drm/renderD*; do
      [[ -r $node/device/vendor ]] || continue
      if [[ $(< "$node/device/vendor") == 0x10de ]]; then
        nvidia_nodes+=("''${node##*/}")
      else
        other_gpu=1
      fi
    done
    if (( other_gpu )); then
      for name in "''${nvidia_nodes[@]}"; do
        if [[ -e /dev/dri/$name ]]; then
          gpu_mask_args+=(--ro-bind /dev/null "/dev/dri/$name")
        fi
      done
    fi

  '';
in
symlinkJoin {
  name = "helium";
  paths = [ nur.repos.Ev357.helium ];
  nativeBuildInputs = [ makeWrapper ];
  postBuild = ''
    # bin/helium is a symlink to the generated bwrap script; patch a copy of it
    script=$(readlink -f $out/bin/helium)
    rm $out/bin/helium
    cp $script $out/bin/helium
    chmod +w $out/bin/helium

    substituteInPlace $out/bin/helium \
      --replace-fail 'cmd=(' '${maskNvidiaNodes}cmd=(' \
      --replace-fail '--dev-bind /dev /dev' '--dev-bind /dev /dev "''${gpu_mask_args[@]}"'

    wrapProgram $out/bin/helium --unset LD_LIBRARY_PATH
  '';
}
