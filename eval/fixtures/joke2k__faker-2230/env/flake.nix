{
  # Pinned environment for the faker fixture (anvil-eval; the graded patch
  # never includes this file).
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/e713fda5ec9fad59317d86214b1ee646a11896ea";
  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      py = pkgs.python3.withPackages (ps: with ps; [
        pytest
        freezegun
        ukpostcodeparser
        validators
      ]);
    in {
      devShells.${system}.default = pkgs.mkShell {
        packages = [ py ];
        # The repo under test is importable from the checkout itself.
        shellHook = ''
          export PYTHONPATH="$PWD''${PYTHONPATH:+:$PYTHONPATH}"
        '';
      };
    };
}
