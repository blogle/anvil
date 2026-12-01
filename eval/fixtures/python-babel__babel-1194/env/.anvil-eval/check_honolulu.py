"""Public check for python-babel__babel-1194, derived from the issue.

The issue: `get_timezone_name('Pacific/Honolulu', 'short', locale='en_GB')`
returns the no-inheritance placeholder '∅∅∅'. The fix must return a real
name (the metazone long name) instead of the placeholder glyphs.
"""
import os
import sys

sys.path.insert(0, os.getcwd())  # the repo under test is the checkout itself

import babel.dates

name = babel.dates.get_timezone_name("Pacific/Honolulu", "short", locale="en_GB")

assert "\u2205" not in name, (
    f"get_timezone_name('Pacific/Honolulu', 'short', locale='en_GB') still"
    f" returns the no-inheritance placeholder: {name!r}"
)
assert name.strip() and not name.startswith("\u2205"), (
    f"get_timezone_name('Pacific/Honolulu', 'short', locale='en_GB') returned"
    f" no usable name: {name!r}"
)
print(f"en_GB short Honolulu zone name: {name!r}")
