Awkward Korean Company Names
The ko_KR locale generates company names in an unnatural and unrealistic format.
For example: `(주) 김박김`
This format is not used in real Korean company names. In actual usage, company names typically follow patterns like: `(주) 미래소프트`, `주식회사 한빛시스템`

**Proposed Solution**
- Replace last_name-based formats with realistic company name components.
- Introduce a list of common Korean business keywords (e.g., "미래", "한빛", "코리아") and suffixes (e.g., "테크", "소프트", "랩스").
- Refactor formats to avoid repetitive or unnatural name construction.

