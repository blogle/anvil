{
  # Pinned environment for the streamlink fixture (anvil-eval; the graded
  # patch never includes this file).
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/46f125202037eafd42c1b9779e55cb3f0260e739";
  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      py = pkgs.python3.withPackages (ps: with ps; [
        pytest
        pytest-trio
        versioningit
        setuptools
        lxml
        pysocks
        trio
        trio-websocket
        requests
        requests-mock
        websocket-client
        isodate
        pycountry
        pycryptodome
        freezegun
        mock
      ]);
    in {
      devShells.${system}.default = pkgs.mkShell { packages = [ py ]; };
    };
}
