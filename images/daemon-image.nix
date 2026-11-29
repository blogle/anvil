{ pkgs, nix2container, anvild }:
nix2container.buildImage {
  name = "anvil-daemon";
  tag = "latest";
  copyToRoot = pkgs.buildEnv {
    name = "anvil-daemon-root";
    paths = [ pkgs.cacert ];
    pathsToLink = [ "/etc" ];
  };
  config = {
    Entrypoint = [ "${anvild}/bin/anvild" ];
    Env = [ "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt" ];
    ExposedPorts."8788/tcp" = { };
  };
}
