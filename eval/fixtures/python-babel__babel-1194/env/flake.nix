{
  # Pinned environment for the babel fixture (anvil-eval; the graded patch
  # never includes this file).
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/299563c31d97070fc1ee4654337f532129d874ba";
  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      py = pkgs.python3.withPackages (ps: with ps; [
        pytest
        freezegun
        pytz
        tzdata
      ]);
    in {
      devShells.${system}.default = pkgs.mkShell { packages = [ py ]; };
    };
}
