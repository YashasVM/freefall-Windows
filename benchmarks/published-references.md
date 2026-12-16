# Published comparison references

Checked 2026-12-16. These are attributed reference points, not locally reproduced
results. Do not calculate a speedup between different rows in this table.

| System/source | Reported measure | Scope and limitation |
|---|---|---|
| OpenAI Skydive Default | 17x faster response than existing ChatGPT computer use | Vendor visual-observation-to-click test, same model; no absolute latency distribution supplied in the article |
| OpenAI Skydive Fastest | 26x faster response than existing ChatGPT computer use | Different service tier; same vendor-defined baseline |
| OpenAI Skydive | Around 2 minutes per OSWorld 2.1 task versus 11 minutes before, with similar accuracy | Vendor task aggregate; not our six fixture tasks or an independently measured Windows result |
| Upstream Freefall README at `736c837` | 736 ms for five decision judgments versus 2,619 ms to first planner text | One observation; different workloads, explicitly not a benchmark |
| Upstream Dexter integration README | About 0.95 s per step on M1 Pro; about 0.13 s on a 4090-class GPU described as a design expectation | Optional pointer lane only; no Windows accuracy or comparable end-to-end distribution established |
| This Windows port | Offline Python component baseline in `results/` | No model, screen capture or injected input. Existing code, before port implementation |

Skydive claims and benchmark description: [OpenAI, Meet Skydive, December 14,
2026](https://openai.com/index/meet-skydive/). The announcement describes a macOS
release and future Windows availability; we have not measured Skydive on a Mac.

Freefall observations: [upstream README at the audited revision](https://github.com/walidboulanouar/freefall/blob/736c837/README.md).
The original commands are documented in [scripts/bench_speed.py](../scripts/bench_speed.py)
and [src/freefall/bench_live.py](../src/freefall/bench_live.py).

For an honest upstream-versus-port comparison, first run the same source benchmark
on the same Windows machine, with pinned settings. Current `src/freefall` code is
unchanged from upstream; this is our starting point, not evidence of an improvement.
After implementation, run the same fixture and planner/decider configuration on
upstream Windows preview and our client, then add macOS results as a separately
labeled platform comparison. Keep cold start and warm runs separate.

OSWorld claims need reproduction with its actual version, task set, evaluator,
timeouts and success criteria. Our fixture manifest is not an OSWorld score.
