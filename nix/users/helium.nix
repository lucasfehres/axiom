{ symlinkJoin, makeWrapper, nur }:

# Helium runs in an FHS sandbox with an older glibc, so a leaked nixpkgs
# LD_LIBRARY_PATH (e.g. from the claude-code wrapper) crashes it on startup.
symlinkJoin {
  name = "helium";
  paths = [ nur.repos.Ev357.helium ];
  nativeBuildInputs = [ makeWrapper ];
  postBuild = ''
    wrapProgram $out/bin/helium --unset LD_LIBRARY_PATH
  '';
}
