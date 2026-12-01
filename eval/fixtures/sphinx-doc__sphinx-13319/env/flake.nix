{
  # Pinned environment for the sphinx fixture (anvil-eval; the graded patch
  # never includes this file).
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/d6133526472eb11a863eb6e679b104086ef291bf";
  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      py = pkgs.python3.withPackages (ps: with ps; [
        pytest
        docutils
        jinja2
        pygments
        babel
        alabaster
        snowballstemmer
        imagesize
        requests
        packaging
        sphinxcontrib-applehelp
        sphinxcontrib-devhelp
        sphinxcontrib-htmlhelp
        sphinxcontrib-jsmath
        sphinxcontrib-qthelp
        sphinxcontrib-serializinghtml
        roman-numerals-py
        defusedxml
        typing-extensions
        lxml
        html5lib
      ]);
    in {
      devShells.${system}.default = pkgs.mkShell { packages = [ py ]; };
    };
}
