{pkgs, ...}: {
  packages = [
    pkgs.git
    pkgs.jujutsu
    pkgs.jq
    # For trying the go discoverer and go_binary against a real toolchain.
    pkgs.go
    # Builds the website in site/.
    pkgs.zola
    # For the compiler cache tests against a real sccache.
    pkgs.sccache
  ];

  languages.rust = {
    enable = true;
    channel = "stable";
  };

  enterTest = ''
    cargo test
  '';
}
