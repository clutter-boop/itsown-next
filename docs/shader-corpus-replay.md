# Private shader corpus replay

## One-time capture (Windows)

Before rerunning the game, check
`%LOCALAPPDATA%\larp\cache\pipelines\created-shaders.bin` (or
`%LARP_CACHE_DIR%\pipelines\created-shaders.bin` if the launcher overrides
the cache root). It contains original containers for saved pipeline
creations, including the crash pair if those creations were saved. An
operator can extract the two records by their BLAKE3 hash prefix; the
replay takes the extracted `.cdxil` files, not the whole cache.

1. Quit Americas Launcher fully. In PowerShell, set the user variable:
   `[Environment]::SetEnvironmentVariable('LARP_SHADER_SAVE', "$env:LOCALAPPDATA\larp\shader-corpus", 'User')`.
   Reopen the launcher from Start or Explorer so it gets the updated
   Windows environment, and reach the scene once. The normal release build
   is sufficient. The runner reads the variable directly from its process
   environment; the launcher must pass that environment through.
2. In `%LOCALAPPDATA%\larp\shader-corpus`, find
   `674e860f9713b8ce.mesh.cdxil` and `fb93cb23cbe58dc0.pixel.cdxil`.
   Send just those two files through the approved private channel, if
   authorized to share them. If one is missing, say which; don't send a full
   dump. Do not attach them to a PR or commit them.
3. Unset it with
   `[Environment]::SetEnvironmentVariable('LARP_SHADER_SAVE', [NullString]::Value, 'User')`
   and fully restart the launcher before taking performance measurements.

The runtime writes `<first 16 hex digits of the input BLAKE3>.<stage>.cdxil`
(the original shader container) the first time it requests a translation in
that process, even on a disk-cache hit. If it has host output, it also
writes a sibling `.dxil` before the subsequent replacement step. These are
synchronous writes and can add latency during startup or play: do not
benchmark with capture on. The replay uses only `.cdxil`. Shaders whose
translation isn't requested might not be written.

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
draw-time hang on a physical GPU. CI always runs synthetic self-tests;
the private corpus runs separately when configured.

## Set up the private corpus in Windows CI

Upload only shaders you are authorized to share. Use this only in a
repository where everyone with branch write access is trusted with
the corpus. The workflow runs the private replay on main pushes,
same-repository PRs, and manual dispatches with access to the secrets.
Fork PRs and unconfigured runs get only the synthetic self-tests.
The corpus is unpacked outside the checkout in the runner's
temporary directory and is not uploaded as a build artifact.

Use a gzip tar with paths relative to the corpus root, not an enclosing
directory if providing `pairs.txt` or `baseline.json`. The workflow
automatically pairs the two named crash shaders when both are present
and there is no `pairs.txt`. A root-level `baseline.json`, if present,
enables the portable codegen baseline check.

**Small corpus (recommended).** From a Bash shell with GitHub CLI access,
set the repository Actions secret using stdin. Replace the path with the
private corpus folder; it should contain only the inputs to share.
The **base64 value** must fit GitHub's 48 KB limit (roughly 36 KiB of
compressed tar data).

```bash
set -o pipefail
tar -C "/path/to/private/shader-corpus" -czf - . | base64 | tr -d '\r\n' | gh secret set LARP_SHADER_CORPUS_TAR_GZ_B64 --repo clutter-boop/itsown-next
```

**Larger corpus.** Store the `.tar.gz`, `.tgz`, or `.zip` at a durable
private HTTPS endpoint. Set the Actions secret `LARP_SHADER_CORPUS_URL`
to that endpoint and, if it requires a bearer token, set
`LARP_SHADER_CORPUS_TOKEN` to a read-only token for the archive. Remove
any `LARP_SHADER_CORPUS_TAR_GZ_B64` secret to use the URL fallback.
Do not use a public URL or an expiring Actions artifact. An archive
that is configured but cannot be fetched or contains no `.cdxil` files
fails CI instead of silently skipping.
