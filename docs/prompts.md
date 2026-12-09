# Prompt files and model contracts

Prompt texts live in `prompts/*.md` in the repository and are bundled into the binary as the defaults. A customized prompt is stored in the Menvane database and replaces the bundled text; it is edited in **Settings → Prompts**, where **Restore default** drops the customization. A change applies to the next job or delivery, with no daemon restart.

---

## 1. Prompt inventory

The active prompt templates are:

| File | Used by | Role | Format |
|---|---|---|---|
| [`prompts/chain.md`](../prompts/chain.md) | `chain` stage | Judges whether consecutive turns belong to the same task | Strict JSON schema |
| [`prompts/extraction.md`](../prompts/extraction.md) | `extract` stage | Extracts a structured episode from a closed chain of turns | Front matter + Markdown |
| [`prompts/delivery_episodes.md`](../prompts/delivery_episodes.md) | Session start | Template wrapper for the session start index | Text template |
| [`prompts/delivery_related.md`](../prompts/delivery_related.md) | Each prompt | Template wrapper for the episodes related to a prompt | Text template |

---

## 2. Model contracts

### 2.1 `chain.md` (continuation judge)
- **Role:** Evaluates whether a new turn continues the work of the previous turn or starts a distinct task.
- **Input:** The previous turn's final reply (under `Previous final reply:`) and the new turn's user request (under `New request:`).
- **Output contract:** Strict JSON schema returning `{"continuation": boolean, "reason": string}`.
- **Language:** The `reason` is written in Brazilian Portuguese.

### 2.2 `extraction.md` (episode extraction)
- **Role:** Distills all events of a closed continuation chain into a focused episode.
- **Input:** The normalized event stream of the chain, with stable headers that the extraction parser depends on: `Projeto:` and `Data do turno:`, then `Pedidos do usuário, em ordem:` (the numbered user requests, from which the objective is written), then one `===== TURNO n =====` block per turn with its events labelled `[eN] Usuário:`, `[eN] Comando:`, `[eN] Saída de eM:` and `[eN] Resposta:`.
- **Output contract:** Markdown document with YAML front matter:
  ```markdown
  ---
  title: Concise title
  objective: The task the user wanted done, from the request list only (at most 40 words)
  summary: Work done and final state
  ---
  Markdown narrative body detailing commands, outputs, and findings.
  ```
- **Language:** The prompt asks for titles and body prose in English, whatever the language of the input. Code, identifiers, paths, commands and error strings are kept verbatim.

### 2.3 `delivery_episodes.md` (session start template)
- **Role:** Formatting template for the session start index (`<menvane-episodes>`).
- **Content:** The delimiter tags, what episodes are, which MCP tools exist (`search_episodes`, which covers every project and machine, and `get_episode`), when to use them, and how far to trust the summaries. The episode lines, or "No episodes.", replace `{content}`.
- **Requirements when saved:** It must contain `{content}`, `<menvane-episodes>` and `</menvane-episodes>`. Otherwise the save is rejected.

### 2.4 `delivery_related.md` (per-prompt template)
- **Role:** Formatting template for the episodes related to a prompt (`<menvane-related-episodes>`), injected with that prompt.
- **Content:** The delimiter tags, what the listed episodes are, and when to open one with `get_episode`.
- **Requirements when saved:** It must contain `{content}`, `<menvane-related-episodes>` and `</menvane-related-episodes>`. The same rule as 2.3 applies.

---

## 3. Installation and updates

- **Installer behavior:** `scripts/install.sh` installs only the binary; the default prompts are inside it, so upgrading the binary also upgrades every prompt that has not been customized.
- **Customizations:** Stored in the database, one row per customized prompt. Text identical to the bundled one is not kept as a customization.
- **Migration:** Prompt files from an older installation (`~/.config/menvane/prompts/` or the paths named by the former `*_prompt_file` settings) are imported once, when they differ from the bundled text. The files are left on disk and are not read again.
- **Reloading:** A saved prompt applies to the next chain, extraction or delivery run, with no restart.
