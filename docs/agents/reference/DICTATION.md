# Dictation

Hold **Super+H**, speak, and let go to type into the focused field; **Super+Shift+H** starts listening and finishes on its next press. The helper transcribes speech locally with OpenAI's Whisper on RTen and sends no audio or text over the network (it runs unconfined to download models, so this is helper behavior rather than a network sandbox). Off until turned on in Settings → **Dictation**, which downloads the chosen model once.

## Authority

Dictation is not an input method: the helper never sees `zwp_input_method_v2` or `zwp_virtual_keyboard_v1`, holds no keyboard lease, and receives no keys. Authority is what the generation relays (`crates/seeddesk-desktop/src/desktop/dictation.rs`), so no broker change is needed:

- The broker authenticates every desktop-service request by kernel-verified launch identity. The generation answers service `dictation` only for Settings (choices) and registry application `dictation` (helper), and from the helper only for the launch instance holding its watch while dictation is on.
- The helper may answer only the shortcut-started session, once. The session records the keyboard lease of the program window holding the keyboard at press; if none, nothing opens and the overlay says to click into a field.
- Returned words are sanitized to characters (line breaks and tabs become spaces, other control characters dropped, max 16 KiB) and typed via `InputRoutingAction::InsertText` (the emoji picker's path) in `MAX_INSERTED_TEXT_BYTES` chunks against that lease: `zwp_text_input_v3` fields (and X11 programs through their bridge while an input method is chosen) get one commit; anything else gets exact character keys as for emoji. Return, Backspace, Escape, and modifiers can never be expressed.
- If the lease is stale on arrival, text falls back to the clipboard (where other apps in the session can read it while it stays there) and the overlay says so. Locking ends the session in the lock answer that raises the curtain; nothing is typed or copied behind it.
- Turning dictation off, or **Turn off and delete the speech model**, answers the watch with `quit` (closing it) and refuses later helper requests.
- With dictation off no helper runs, and the desktop can ask only a running helper to delete its model. Settings then offers **Delete the speech model** while one is on disk and removes the account's models directory itself (`look_at_models` in `apps/settings/src/pages/dictation.rs`), after asking the desktop again that dictation is still off. It also removes what a helper told to quit and delete left behind. If the files cannot be removed the page says so and the button stays.

## Generation policy

- `PersistentState::dictation` holds `enabled`, `model` (`fast`, `balanced`, `accurate`), and `language` (`auto` or a Whisper code among SeedDesk's interface languages).
- `GenerationState::dictation` holds the watch (request and instance), restart pause, last reported model state, and active session (including whether it hit the 2-minute capture limit); it survives reload. `DesktopServiceSubscriptionRestored` re-establishes a recognised watch by sending `run` `{model}` (an idempotent rejoin when the same model is already listening or ready). While on without a watch, each clock tick counts a 10-tick restart pause and launches the helper in the background.
- Shortcuts `dictation-hold` (Super+H) and `dictation` (Super+Shift+H) are editable, once per press, in the action catalogue under place **Dictation**, and owned by the desktop whether or not dictation is on. Releasing the key that started a hold session finishes listening (`handle_key_policy`), whatever else the release does; a second press of either shortcut finishes listening; pressing while writing says so.
- The `FeedbackKind::Dictation` overlay stands while listening (microphone mark in the recording colour) and while writing (including `LimitWriting` on 2-minute auto-stop), is restored on the next clock tick if replaced by another notice, and counts down for refusals, failures, and `LimitReached` (shown once a 2-minute dictation finishes). Ordinary short-dictation success shows only as the typed text.

## Service `dictation` v1

- Settings: `query`; `set` `{enabled, model, language}`; `retry`; `remove`. Answers `{"result":"dictation","version":1,"enabled","model","language","download":{"state":"off"|"starting"|"downloading"|"ready"|"failed",…},"hold","toggle"}` (`hold` and `toggle` are the bound keys as the shortcut editor shows them) or `{"result":"refused","reason"}`.
- Helper: `watch` (subscription); `model` `{model: {"state":"downloading","done","total"} | {"state":"ready"} | {"state":"failed","problem":"network"|"disk"|"damaged"|"unreadable"}}`; `limit_reached` `{session}`; `heard` `{session, text}`; `failed` `{session, problem: "microphone"|"recognition"}`.
- Watch events: `run` `{model}` on establishment, `model` `{model}`, `listen` `{session, language}`, `stop` `{session}`, `cancel` `{session}`, and final answer `quit` `{remove}`.

## The helper

`apps/dictation` (`noninteractive` repository app) forwards watch events from its reader to one worker (`pipeline.rs`):

- `run` (new or unready model) or `model`: downloads missing model (`store.rs`), opens once to prove it, then closes it (idle helper holds no model); a same-model `run` on a restored watch preserves active recording, opened model, and ready state.
- `listen`: opens default microphone (`seeddesk_sound::microphone`, 48 kHz stereo capture that lights the bar's microphone mark) and opens the model while speaking.
- `stop`, or automatically at the 2-minute ceiling: closes microphone, sends `limit_reached` first when the ceiling was hit, resamples to 16 kHz mono (`audio.rs`), answers silence (peak below 0.003) with empty text without asking the model, transcribes in 30-second windows (`mel.rs`, `whisper.rs`, `tokens.rs`), and closes the model.

Auto-stop at 2 minutes ensures speech past the ceiling is never silently discarded while the microphone appears open; the captured 2 minutes are transcribed and typed as usual, and the overlay notifies of the 2-minute limit. `quit` ends the process, deleting every downloaded model first when asked.

## Models and download

- `models.rs` pins three onnx-community Whisper exports (MIT-licensed weights, 8-bit quantized encoder and merged decoder, plus `tokenizer.json`) by Hugging Face revision, size, and SHA-256: `tiny` 43 MB (Fast), `base` 79 MB (Balanced, default), `small` 252 MB (Accurate).
- Nothing downloads until dictation is turned on. Files write as `*.part` under `$XDG_DATA_HOME/seeddesk/dictation/<model>/`, hashed as bytes arrive, renamed only when size and SHA-256 match under a lock file; once complete, other models' directories are removed. Unopenable models are deleted so **Try again** downloads afresh. Uses the shared HTTP client's `Response::save` (1-hour patience, published size limit).
- RTen reads ONNX through `rten-onnx` 0.26.0, admitted by the audit SeedDesk's maintainer approved in `supply-chain/audits.toml`. Locked RTen crates build with release overflow checks ([why and how](APP_TEXT_FROM_PICTURE_HARDENING.md#ocr-model-arithmetic-hardening)).

- `models.rs` also pins two wav2vec2 models that write the letters heard, German and English (`LetterModel`, Apache-2.0), and `letters.rs` reads a recording with them. Dictation uses neither: they are for apps that cut a voice and need what was said rather than what was meant. Any set of files is `Published`, which the store downloads, verifies and keeps the same way.

## Costs

- Disk: the chosen model, once.
- Memory: no speech model or audio buffer held while idle (only the resident helper process); while dictating, the recording (at most ~23 MB) and opened model (Balanced ~80 MB weights + working buffers).
- CPU: spectrogram and decoding after keys release. On a 32-thread machine, 11 s of speech took 3.3 s (Balanced) and 1.6 s (Fast), with model opening (0.1–0.4 s) overlapping speech.

## Tests and limits

- `crates/seeddesk-desktop/src/tests/dictation.rs`: shortcuts, sessions, sanitizing, authority, withdrawal, lock, restore, clipboard fallback, and Settings' service.
- `src/compositor/headless/dictation.rs`: real broker and generation; helper launch sees no input-method or virtual-keyboard global and receives no key, keys typed while listening reach the program, forged answers are refused, text arrives as one commit without key events, and turning off makes the helper inert.
- `apps/dictation`: pipeline with fake microphone, model store, and recogniser; resampling; Whisper mel filters vs librosa reference values; tokenizer decoding; verified download with fake fetcher.
- `seeddesk-app-network`: `Response::save` streaming, limit, and write failure.
- Not covered yet:
  - Real microphone capture and the real model run in no automatic test; the person approves new VM coverage.
  - Words appear only after the keys are released; nothing streams while speaking.
  - No punctuation or spacing is added between consecutive dictations.
