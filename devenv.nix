{pkgs, ...}: {
  packages = [
    pkgs.git
    pkgs.jujutsu
    pkgs.jq
    # For trying the go discoverer and go_binary against a real toolchain.
    pkgs.go
  ];

  languages.rust = {
    enable = true;
    channel = "stable";
  };

  enterTest = ''
    cargo test
  '';
}
