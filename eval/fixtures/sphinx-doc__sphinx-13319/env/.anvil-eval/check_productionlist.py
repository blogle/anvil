"""Public check for sphinx-doc__sphinx-13319, derived from the issue.

The issue: TextTranslator aligns productionlist continuation lines by
`len(lastname)` instead of the rule-header column `maxlen`, so continuation
lines misalign when production names differ in length. This check renders a
productionlist through the text builder and asserts the alignment.
"""
import os
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, os.getcwd())  # the repo under test is the checkout itself

from sphinx.application import Sphinx

SRC = """
.. productionlist:: python-grammar
   assignment_stmt: (`target_list` "=")+ (`starred_expression` | `yield_expression`)
   target_list: `target` ("," `target`)* [","]
   target: `identifier`
         : | "(" [`target_list`] ")"
         : | "[" [`target_list`] "]"
         : | `attributeref`
"""

srcdir = Path(tempfile.mkdtemp(prefix="anvil-eval-sphinx-"))
(srcdir / "conf.py").write_text("", encoding="utf-8")
(srcdir / "index.rst").write_text(SRC, encoding="utf-8")
outdir = srcdir / "_build" / "text"
doctreedir = srcdir / "_build" / "doctrees"
outdir.mkdir(parents=True, exist_ok=True)

app = Sphinx(
    str(srcdir),
    str(srcdir),
    str(outdir),
    str(doctreedir),
    buildername="text",
)
app.build()

content = (outdir / "index.txt").read_text(encoding="utf-8")
lines = content.splitlines()

# The rule header: name padded to maxlen, then " ::=". Continuation lines
# must align with the rule text column (maxlen-based), not with the last
# production's name length.
header = next(
    line for line in lines if line.strip().startswith("target ") and "::=" in line
)
expected_indent = header.index("::=") + 4

continuations = [
    line for line in lines if line.strip().startswith("|")
]
assert continuations, f"no continuation lines found in output:\n{content}"
for line in continuations:
    actual = len(line) - len(line.lstrip())
    assert actual == expected_indent, (
        f"continuation line indented {actual}, expected {expected_indent}"
        f" (aligned to the rule header):\n{line}"
    )
print(f"productionlist continuation lines align at column {expected_indent}")
