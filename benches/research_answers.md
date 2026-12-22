# Does the budget still hold the answer?

`research` with 5 sources and 2,048 tokens, asked 20 questions: 10 Korean and
10 English, 12 general, 4 scholarly, 4 developer community. A question counts
as answered when every pattern written for it appears in the text returned.

| Run | Questions | Answered | Median tokens | Median time |
|---|---|---|---|---|
| Specialist scopes without DuckDuckGo | `versus_questions.json` | 14/20 | 1,966 | 2.2 s |
| **DuckDuckGo in every scope** | **`versus_questions_2.json`** | **19/20** | **1,951** | **2.1 s** |
| DuckDuckGo in every scope, first set again | `versus_questions.json` | 19/20 | 1,993 | 2.0 s |

rustai 0.6.0, 2026-12-23, macOS on Apple silicon, one run each. The pass mark,
16 of 20, was set before the first run. The first run missed it. The second set
was written after the fix and committed before it was run, so it is the result
to go by; the third row reuses the questions that prompted the fix.

Missed: `vaccine` (nothing on immune memory) and `seoul_weather` (pages came
back without a temperature in them).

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
