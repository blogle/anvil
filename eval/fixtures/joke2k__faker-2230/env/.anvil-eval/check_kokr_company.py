"""Public check for joke2k__faker-2230, derived from the issue statement.

The issue asks that the ko_KR company provider stop generating awkward
last-name concatenations and instead compose names from curated Korean
business keywords (e.g. "미래", "한빛", "코리아") and brand suffixes
(e.g. "테크", "소프트", "랩스"). This check exercises exactly that, with a
fixed seed so it is deterministic.
"""
import os
import sys

sys.path.insert(0, os.getcwd())  # the repo under test is the checkout itself

from faker import Faker

Faker.seed(20250628)

KEYWORDS = ["미래", "한빛", "코리아"]
SUFFIXES = ["테크", "소프트", "랩스"]

fake = Faker("ko_KR")
samples = [fake.company() for _ in range(400)]

keyword_hits = [s for s in samples if any(k in s for k in KEYWORDS)]
suffix_hits = [s for s in samples if any(k in s for k in SUFFIXES)]

assert keyword_hits, (
    "no sampled ko_KR company name contains any of the issue's business "
    f"keywords {KEYWORDS}: the provider still composes names from something else"
)
assert suffix_hits, (
    "no sampled ko_KR company name ends in any of the issue's brand "
    f"suffixes {SUFFIXES}: the provider still composes names from something else"
)
print(f"ko_KR company samples look realistic ({len(keyword_hits)} keyword hits)")
