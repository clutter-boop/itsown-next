# Private shader corpus replay

## One-time capture (Windows)

1. Quit the launcher if it is already running. In PowerShell, set
   `$env:LARP_SHADER_SAVE = "$env:LOCALAPPDATA\larp\shader-corpus"` and start
   the normal launcher or game command **from that same window**. Use the
   normal release build; diagnostics are not required. Reach the scene once.
2. In `%LOCALAPPDATA%\larp\shader-corpus`, find
   `674e860f9713b8ce.mesh.cdxil` and `fb93cb23cbe58dc0.pixel.cdxil`.
   Send just those two files through the approved private channel, if
   authorized to share them. If one is missing, say which; don't send a full
   dump. Do not attach them to a PR or commit them. Close the PowerShell
   window to clear its capture setting.

The runtime writes `<first 16 hex digits of the input BLAKE3>.<stage>.cdxil`
(the original shader container) on first translation and, when it has host
output, a sibling `.dxil` (before the subsequent replacement step). The
replay only needs `.cdxil`; it translates fresh. This is not a dump of all
shaders in the game, and a shader that isn't reached might not be written.

## Replay (no game required)

Place authorized files outside the repo—for example in the same
`%LOCALAPPDATA%\larp\shader-corpus` folder on the test machine. Keep the
inputs, replay logs, and JSON summaries private. If a local
checkout folder is needed, `shader-corpus/` and `.local/` are gitignored.
To compile the real mesh/pixel pair together, place this line in
`pairs.txt` at the corpus root:

```text
674e860f9713b8ce.mesh.cdxil fb93cb23cbe58dc0.pixel.cdxil
```

Pair entries are two whitespace-separated, case-sensitive paths relative
to the root, using `/` for subdirectories. Blank lines and `#` comments
are allowed. Replay also checks each standalone shader with a generated
partner when needed.

In PowerShell, from the repo:

```powershell
$env:LARP_SHADER_CORPUS_DIR = "$env:LOCALAPPDATA\larp\shader-corpus"
$env:LARP_SHADER_CORPUS_OUT = Join-Path $env:LARP_SHADER_CORPUS_DIR "baseline.json"
cargo test --release --locked -p larp-shader --test corpus_replay -- --exact corpus_replay --nocapture
./tools/install-test-warp.ps1
cargo test --release --locked -p larp-shader --features host --test warp_corpus_replay -- --exact warp_corpus_replay --nocapture
```

For a later portable comparison, set `LARP_SHADER_CORPUS_BASELINE` to that
baseline and `LARP_SHADER_CORPUS_OUT` to a different JSON path (or unset
it). With the same input paths and hashes, increases in DXBC bytes, DXIL
bytes, or instruction records fail the comparison. Translation failures
fail even without a baseline. The JSON is deterministic: wall-clock
latencies are printed, not persisted or used to gate.

The portable replay also runs on Linux with the equivalent environment
variables. The WARP replay needs Windows, the provisioned WARP runtime, and
the SDK's DXIL validator. It validates DXIL and creates PSOs using the
shader-derived test state, not the game's full pipeline state, draw
commands, inputs, or bindings. A pass does not reproduce or rule out a
draw-time hang on a physical GPU. CI runs synthetic self-tests only;
never set the private corpus path in CI.
