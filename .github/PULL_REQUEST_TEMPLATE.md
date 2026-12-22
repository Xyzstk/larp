## Summary

<!-- What changed and why? Keep this concise. Link a related issue if one exists. -->

## Benefit and scope

<!-- What user/project problem does this solve? What is deliberately out of scope? -->

## Risk

<!-- LOW / MEDIUM / HIGH. Explain the affected subsystem and plausible failure modes. -->

## Evidence and verification

<!-- List only relevant checks actually run. Delete lines that do not apply. What reviewers ask for by kind of change (translator, defaults, speed, caches, locks, tests): docs/qa-and-regression-guide.md §5. -->
- **Tests / CI:** <!-- For GPU tests: the adapter each ran on, as the test printed it, and any test that skipped or returned early. -->
- **Runtime or hardware validation:** <!-- If the picture can change: stills of named indoor and outdoor spots, last tag against this PR, default upscaler. If it cannot, say why. -->
- **Performance measurements:** <!-- Required only when claiming an optimization or performance improvement. A whole-game frame-rate or pacing claim: PresentMon median, p95 and frames over 100 ms at matched draws, warm start, N starts a side, every `LARP_` diagnostic switch unset unless the PR is about it. A claim for one function or resource path: a focused before/after of that path (docs/agents/hot-paths.md, docs/agents/pull-requests.md); it needs no whole-game run. -->
- **Defaults:** [ ] unchanged  [ ] changed *(list each one, with the `ours put in:` log line before and after)*
- **Premise:** *(what would show this change is wrong, and whether it was tried)*
- **Not verified / reason:**

## Shader / pipeline cache impact

<!-- If applicable: NONE / PARTIAL / FULL, with a short explanation. Otherwise delete. Derive it from the translation key, not just the folder (see docs/qa-and-regression-guide.md §3.2). -->
- [ ] **NONE** — changes no translation-key input: not `larp_shader::sources()` or `scoped_sources()`, the by-hash tables, `shaders/`, `crates/larp-gpu/src/shader_cache.rs`, or blob keys. Edits only to `larp_shader::aux_sources()` or `crates/larp-shader/tests/` stay NONE unless they change an emitted geometry shader's DXIL (`emit/rect.rs`, `emit/bary_gs.rs`)
- [ ] **PARTIAL** — changes only matching programs: scoped sources, by-hash rules, or replacement shaders
- [ ] **FULL** — changes shader translation, `shader_cache.rs`, or cache layout globally

<!-- Separate from the label above: the warm pipeline manifest has its own identity (see section 3.2).
A change to a registered `PIPELINE_SOURCES` file, a hashed `Cargo.lock` dependency, the `rustc` version or `LARP_BUILD_CONFIG`
rebuilds warm manifests once even when the translation cache survives. An inline `#[cfg(test)]` edit counts as part of its containing
source file: in a registered pipeline source it is `Cache: NONE` plus a warm-manifest rebuild; in a core `larp-shader` source
it is `Cache: FULL` plus a warm-manifest rebuild. A standalone test file under `crates/larp-shader/tests/` is neither. -->
- [ ] **Warm pipeline manifests rebuild once** (which input, and why)

## Compatibility and invariants

<!-- Mention affected platforms, drivers, shared callers, PSO blob scoping, or other relevant invariants. Delete if not applicable. -->

## PR hygiene

- [ ] One focused, reviewable change
- [ ] No binaries, proprietary assets, game dumps, or unrelated generated files
- [ ] Linux shell/environment files use LF line endings, if changed
