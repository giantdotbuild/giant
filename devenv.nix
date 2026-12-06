{pkgs, ...}: {
  packages = [
    pkgs.git
    pkgs.jujutsu
    pkgs.jq
  ];

  languages.rust = {
    enable = true;
    channel = "stable";
  };

  enterTest = ''
    cargo test
  '';
}
