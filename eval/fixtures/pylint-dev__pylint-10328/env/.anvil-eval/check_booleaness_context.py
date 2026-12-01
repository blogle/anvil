"""Public check for pylint-dev__pylint-10328, derived from the issue.

The issue: in an assignment context, `res = z != []` must not be suggested
as "simplify to z" — that changes semantics. The fixed checker suggests
`bool(z)` outside boolean contexts and keeps the plain simplification inside
them. This check pins exactly that distinction.
"""
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.getcwd())  # the repo under test is the checkout itself

SNIPPET = """\
empty_list = []
result = empty_list != []
if empty_list != []:
    pass
"""

workdir = tempfile.mkdtemp(prefix="anvil-eval-pylint-")
snippet_path = os.path.join(workdir, "probe.py")
with open(snippet_path, "w") as snippet:
    snippet.write(SNIPPET)

# Run from a scratch cwd (so the repo's own pylintrc is not discovered) with
# the repo on PYTHONPATH (so its checker code is the one under test).
run = subprocess.run(
    [
        sys.executable,
        "-m",
        "pylint",
        "--disable=all",
        "--enable=use-implicit-booleaness-not-comparison",
        "probe.py",
    ],
    capture_output=True,
    text=True,
    cwd=workdir,
    env={**os.environ, "PYTHONPATH": os.getcwd()},
)
output = run.stdout + run.stderr

assignment_suggestion = False
for line in output.splitlines():
    if ":2:" in line and "C1803" in line:
        if "bool(empty_list)" in line:
            assignment_suggestion = True
        else:
            raise AssertionError(
                "the assignment-context comparison is still suggested as a"
                " plain simplification:\n" + line
            )

assert assignment_suggestion, (
    "no suggestion for the assignment line; checker output:\n" + output
)
print("assignment-context suggestions use bool(...)")
