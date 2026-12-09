# Evaluation and quality criteria

Quality is judged in two places: the retrieval measured in the lab before the episodes-only model, and the telemetry the running daemon records to calibrate it. The lab harness lives outside this repository, in the lab workspace (`ep/`).

---

## 1. Laboratory testbed

The retrieval was reproduced over real developer data:

- **Episodes:** 352 episodes extracted from real agent sessions.
- **Prompts:** 60 real prompts. Only 27 of them had any useful episode, so most prompts should inject nothing.
- **Labels:** 427 pairs of prompt and episode, labelled by Claude as useful or not.

---

## 2. Retrieval results (2026-10-23)

The ranking metric is the share of useful episodes found among the top 3, for all episodes, for episodes of the prompt's own project, and for episodes of other projects.

| Ranking | Total | Same project | Other project |
|---|---|---|---|
| Objective only (the earlier search) | 0.57 | 0.60 | 0.46 |
| Section vectors | 0.62 | 0.68 | 0.46 |
| Exact term (BM25) | 0.51 | 0.47 | 0.62 |
| Combined (RRF) | 0.68 | 0.65 | 0.77 |
| Combined + project boost | 0.72 | 0.70 | 0.77 |

The combination helps most with episodes of other projects, which are the facts about the environment that the earlier search missed.

**Gate:** with a precision of at least 0.8, the best rule was a best-section cosine of at least 0.81, with at most 3 episodes. It injects for 12 of the 60 prompts, with precision 0.83 and recall 0.19. Requiring agreement with BM25 did not improve precision, so the gate uses the cosine only.

**Initial parameters:**
- gate 0.81 and at most 3 episodes per prompt;
- 50 candidates per list, RRF with k = 60;
- project boost 0.01 and host boost 0.01 (the host boost was not tested, since all episodes came from one machine);
- sections cut at 2,000 characters.

**Limitations:** the sample is small, and one or two labels move the precision by about 10 points. The production telemetry is what recalibrates these values.

---

## 3. Calibration with production telemetry

The **Atividade** page ([retrieval and delivery, section 7](retrieval-and-delivery.md#7-telemetry-atividade)) records the ten best candidates of every prompt (plus the injected ones) and the entries of every session start, with its components, and whether the agent opened the episode afterwards. Two patterns guide the gate:

- **Injected and never opened:** the episode was noise for that prompt. Repeated across prompts, it points to a threshold that is too low.
- **Left out and later opened:** the agent went looking for an episode the gate had kept back. Repeated, it points to a threshold that is too high.

The dashboard summarizes both: the share of prompts that received an injected episode, and the open rate of injected episodes.

---

## 4. Evaluation criteria

Episode quality and retrieval accuracy are judged by the criteria below, in real-world sessions compared with the same agents without Menvane:

- **Questions asked:** Count of clarifications requested from the developer.
- **Commands spent rediscovering:** Shell probes (`ps`, `netstat`, directory checks) wasted re-learning environment details.
- **Repeated errors:** Frequency of hitting previously encountered traps and gotchas.
- **Adaptation speed:** Number of sessions required for an agent to adopt an environment change (e.g., service port change from 5000 to 5050).
