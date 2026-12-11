# HUD and STT accuracy plan (2026-12-11)

## Problem

Mod+R dictation shows a live HUD (`live_text`) while Nemotron streams ASR, then refines and types via ydotool. The caption and produced text often disagree. Goals: (1) separate display bugs from intentional partial-vs-final behavior from recognizer/refine error, (2) one trustworthy final HUD line that matches what is typed, (3) improve local accuracy on **the same** checkpoint `nvidia/nemotron-3.5-asr-streaming-0.6b` via decode-time phrase boosting—not a model swap, not Whisper `initial_prompt`, no cloud ASR, no fine-tune.

The live stack is a Hugging Face faster-whisper shim today. Its `transcribe()` drops `initial_prompt` (a Whisper API). This model is cache-aware RNN-T; glossary bias must happen in a NeMo-appropriate decode path, not through the shim.

## Evidence

### Checkout and runtime drift

- Canonical repo: `/home/vic/.local/share/whisper-stt/whisper-overlay`, branch `worktree-dictation-hud`.
- STT sibling: `~/.local/share/whisper-stt/nemotron-shim/`, `realtime-stt-server.py`, Nemotron 3.5 streaming 0.6B on `127.0.0.1:7007`, Bonsai punctuate on `127.0.0.1:8080`.

### Three failure classes (verified symbols)

**(a) Final HUD plaintext ≠ typed plaintext (bug class)** — `finalize_dictation_line`, `dictation_corrected_plain`, `UiAction::Refined`, `hud_markup_for_corrected`, `prepare_payload` (`keyboard.rs`). Interim gap: `result` shows phrase-only path before full `dictation_corrected_plain`. `refined_hud_session_accepted` / stale `Refined`. Trailing-space skew vs `dictation_payload`. `StatusMessage` / grammar on `status_label` vs `live_text`.

**(b) Held-key partials ≠ final paste (by design)** — `should_apply_live_model_result_to_hud`, realtime vs `utterance`/`result` kinds, synthetic word colors in shim.

**(c) HUD and paste both wrong vs clear speech (ASR / refine)** — shim ignores `initial_prompt`; rescore fallback; `refine_text_with_llm`, `clamp_refine_hearing`, `apply_eous_design_phrase`; no decode-time biasing on finals yet.

## Decision

**Keep `nvidia/nemotron-3.5-asr-streaming-0.6b`.**

**Landing order:** Phase 1–2 **display contract on the current HF shim** (Rust overlay only). **NeMo cache-aware streaming** beside/replacing the Python server is a **later** land, gated by an offline spike (below). Do not swap `systemd` daily STT to NeMo until the spike passes.

**Display contract:** One final plaintext from `dictation_corrected_plain` for HUD and ydotool. Listening partials are dimmed and labeled—not the finished line. After `kind=result`, while Bonsai runs, show refining or a dimmed ASR preview—not `apply_eous_design_phrase(asr)` painted as the final caption. Trailing space from `prepare_payload` is typing-only, not HUD caption.

**Phrase boosting (NeMo, later):**

- **Listening partials stay unboosted.** Boost **only** the lookahead-13 **final** for the utterance. That boosted final feeds the post-release HUD and ydotool. Do **not** put the phrase list on short-lookahead partials (short context + boost paints glossary words before the audio earns them).
- **Boost list ≠ glossary.** `~/.config/whisper-overlay/glossary.txt` remains the **post-process restore** list (Bonsai/overlay). It is the wrong boost list: it has EOUS and EOUS design, it omits Grok, and it has short tokens (PR, PHP, repo, branch) that RNNT scores 2–3 can force. Maintain a **separate short file** of product phrases; first entries: `"EOUS design"` and `"Grok"`. **Do not boost bare `EOS`.** Do not edit `glossary.txt` in the boosting pass unless deliberately reconciling restore vs decode (out of scope here).
- After first boosting land: append accepted `custom_words` from `~/.local/share/stratacorrect/learning-data.json` onto the phrase list so corrections and decoder stay aligned—**not implemented in this pass**.
- RNNT boost score ~**2–3** (not CTC 8–10). Cache the boosting tree by a **hash of the boost list** (not the full glossary file). English language prompt for this dictation. Attention context **[56, *]** for this multilingual checkpoint.
- **Spike before NeMo becomes daily:** Real mic clips—EOUS design, Grok, one sentence with none of the boosted phrases, one ordinary sentence—scored on the **current shim** and once **offline through NeMo** at boost ~2–3; VRAM with **Bonsai 8B still loaded**; a negative clip must **not** gain a boosted phrase; `systemd` keeps the shim until the spike passes; shim rollback stays available. If offline boost misses those names or VRAM does not fit, **stop**—do not swap the daily server.
- **Alternate runtime:** NeMo-Speech.cpp `speech_contexts` only with a GGUF that embeds SentencePiece (stock GGUFs can silence boosting). Same checkpoint reconvert per NVIDIA docs if needed.

**Bonsai 8B** on `127.0.0.1:8080` stays punctuation; boosting does not punctuate. `apply_eous_design_phrase` and Whisper rescore remain **fallbacks** until boosted finals pass the clip set.

References: [NeMo word boosting](https://docs.nvidia.com/nemo/speech/latest/asr/asr_customization/word_boosting.html), [NeMo-Speech.cpp customization](https://github.com/NVIDIA/NeMo-Speech.cpp/blob/main/docs/asr/customization.md).

## Alternatives rejected

- **Parakeet TDT 0.6B v3** — word boosting marked No for that line.
- **Whisper large/turbo as primary** — soft-prompt API, VRAM beside Bonsai, splits caption and typed line.
- **Whisper `initial_prompt` on the shim** — dropped in `transcribe()`; wrong API for RNN-T.
- **HUD-only / wider `apply_eous_design_phrase`** — brittle; not decode bias.
- **Same phrase list on partials and finals** — rejected; causes false early phrases on HUD.
- **Boost from `glossary.txt` directly** — wrong vocabulary and short-token false positives.
- **Cloud ASR / fine-tuning** — out of scope.
- **Trust unlabeled live partials as final** — streaming ASR.

## Phases

### Phase 0 — Baseline truth

Record binary drift (HEAD, hash, uncommitted Rust). Confirm running server is the HF shim. No NeMo swap.

### Phase 1 — Display contract (Rust, current shim)

Dim labeled listening partials while Mod+R held. On `result` before refine: refining/dimmed ASR preview—not phrase-only final. After refine: HUD and ydotool from `dictation_corrected_plain`. Grammar `StatusMessage` off `live_text` when the final line shows. `Refined` session race handled via `refined_hud_session_accepted`.

### Phase 2 — Boost list + NeMo spike (offline)

Author separate boost phrase file. Offline NeMo run at boost ~2–3 on the clip set; VRAM with Bonsai loaded; negative control; document pass/fail. **No `systemd` server swap** in this phase.

### Phase 3 — NeMo runtime land (after spike pass)

Cache-aware streaming; per-stream `key_phrases_list` from boost file; boost **finals only**; tree cache by boost-list hash; context **[56, *]**, English prompt. Retire rescore/`apply_eous_design_phrase` for boosted terms once clips pass. Append learning `custom_words` to boost list.

### Phase 4 — Bonsai stays punctuation

Tune word budget from logged failures only. Keep `clamp_refine_hearing`.

### Phase 5 — Land

Per repo branch practice. No cloud ASR. No fine-tune.

## Acceptance

1. **Final parity:** HUD final plaintext equals typed text except non–Voice-Notes trailing space (normalized in compare).
2. **Partials unambiguous:** Listening partials dimmed/labeled; not mistaken for post-refine result.
3. **No phrase-only interim final:** `result` before Bonsai does not show `apply_eous_design_phrase(asr)` as the finished caption.
4. **Boosted decode (after Phase 3):** Spoken “EOUS design” and “Grok” from phrase boosting on **finals only**; negative clip does not gain a boosted phrase.
5. **Plan explicit:** Partials unboosted; boost list separate from `glossary.txt`; NeMo not daily until spike passes.
6. **Regression:** `cargo test --bin whisper-overlay`; installed binary matches landed build when installed.

## Risks

- **Boost on partials** — false early glossary words on HUD; rejected by design.
- **Boost score too high** — forces unspoken phrases; stay ~2–3 on RNNT.
- **Wrong boost vocabulary** — using `glossary.txt` forces PR/PHP/repo; use dedicated phrase file.
- **GGUF without SentencePiece** — boosting silently off (Speech.cpp).
- **NeMo VRAM beside Bonsai** — spike must measure on 16GB GPU.
- **Wrong attention [70, *] on 3.5** — use [56, *].
- **Premature NeMo swap** — mitigated by spike + shim rollback.
- **Restart drops in-flight Mod+R** — hud-stt-heal / manual restart loses session.
- **`Text file busy`** — stop unit before copying binary.