# Does the budget still hold the answer?

`research` with 5 sources and 2,048 tokens, asked 20 questions: 10 Korean and
10 English, 12 general, 4 scholarly, 4 developer community. A question counts
as answered when every pattern written for it appears in the text returned.

Through the MCP server, 0.7.0, everything in the reply counted:

| Questions | Answered, two runs | Median tokens | Median time |
|---|---|---|---|
| **`versus_questions_2.json`** | **19 and 20 of 20** | **1,903 and 1,910** | **1.8 and 1.9 s** |
| `versus_questions.json` | 18 and 18 of 20 | 1,926 and 1,956 | 1.9 and 2.0 s |

2026-12-23, macOS on Apple silicon. The second set is the one to go by: the
first was used to find what was wrong.

## How it got here

The pass mark, 16 of 20, was set before anything was run.

| Build | First set | Second set |
|---|---|---|
| Scholarly and community scopes without DuckDuckGo | **14** | |
| DuckDuckGo in every scope (0.6.0, Python client) | 19 | 19 |
| The MCP server, Wikipedia listed ahead of DuckDuckGo | 17 | 17 |
| The same, DuckDuckGo first | 18, 18 | 19, 20 |

The second set was written after the first failure and committed before it was
run. Expect a question or two either way between runs: search results change by
the minute, and four of five questions missed at 17 were answered when asked
again with nothing changed. The last row is therefore weak evidence for the
order, which was chosen because it is the library's own.

`seoul_weather` was missed every time: weather pages fill in the temperature
with a script, and nothing here runs one.

## What this does not show

- No model is in the loop. The words of an answer being present is not a model
  answering correctly.
- One person wrote the questions and the patterns.
- Search engines answer differently by day and place.
- wigolo was not installed or measured. Nothing here says rustai is better or
  worse than it.

```bash
python benches/versus_wigolo.py --only rustai --questions benches/versus_questions_2.json
```
