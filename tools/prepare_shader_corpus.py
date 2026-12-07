"""Prepare an authorized shader corpus in the Windows CI runner's temp directory."""

import base64
import gzip
import ntpath
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile


PAIR = ("674e860f9713b8ce.mesh.cdxil", "fb93cb23cbe58dc0.pixel.cdxil")


class CorpusError(ValueError):
    pass


def reserved(part):
    if hasattr(ntpath, "isreserved"):
        return ntpath.isreserved(part)
    return PureWindowsPath(part).is_reserved()


def destination(root, name):
    path = PurePosixPath(name)
    if path.is_absolute() or any(
        p == ".." or reserved(p)
        or p.endswith((" ", ".")) or any(c in '<>:"\\|?*' or ord(c) < 32 for c in p)
        for p in path.parts
    ):
        raise CorpusError("Invalid path in shader corpus archive.")
    return root.joinpath(*path.parts)


def extract(archive, root, *, allow_zip):
    def write(name, open_member):
        path = destination(root, name)
        if path.suffix != ".cdxil" and path not in (root / "pairs.txt", root / "baseline.json"):
            return
        path.parent.mkdir(parents=True, exist_ok=True)
        with open_member() as src, path.open("xb") as dst:
            shutil.copyfileobj(src, dst)

    if allow_zip and zipfile.is_zipfile(archive):
        with zipfile.ZipFile(archive) as bundle:
            for member in bundle.infolist():
                if not member.is_dir():
                    write(member.filename, lambda: bundle.open(member))
    else:
        with gzip.open(archive, "rb") as stream, tarfile.open(fileobj=stream, mode="r:") as bundle:
            for member in bundle:
                if member.isfile():
                    write(member.name, lambda: bundle.extractfile(member))
                elif not member.isdir():
                    raise CorpusError("Shader corpus tar must contain only regular files and directories.")
            # Tar stops at its end marker; read through the gzip trailer to detect truncation.
            while stream.read(65536):
                pass


def prepare(env):
    part1 = env.get("LARP_SHADER_CORPUS_TAR_GZ_B64", "").strip()
    part2 = env.get("LARP_SHADER_CORPUS_TAR_GZ_B64_2", "").strip()
    if part2 and not part1:
        raise CorpusError("LARP_SHADER_CORPUS_TAR_GZ_B64_2 is set without LARP_SHADER_CORPUS_TAR_GZ_B64.")
    encoded = part1 + part2
    url = env.get("LARP_SHADER_CORPUS_URL", "")
    if not encoded and not url:
        print("Private shader corpus not configured; running synthetic self-tests only.")
        return

    temp = Path(env["RUNNER_TEMP"])
    root = temp / "shader-corpus"
    root.mkdir()
    try:
        with tempfile.TemporaryDirectory(dir=temp) as staging:
            archive = Path(staging) / "corpus"
            if encoded:
                archive.write_bytes(base64.b64decode(encoded, validate=True))
            else:
                token = env.get("LARP_SHADER_CORPUS_TOKEN", "")
                if "\r" in token or "\n" in token:
                    raise CorpusError("Shader corpus token contains a line break.")
                args = ["curl", "-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https",
                        "--output", str(archive)]
                header = None
                if token:
                    args.extend(("--header", "@-"))
                    header = f"Authorization: Bearer {token}\n".encode()
                result = subprocess.run(
                    [*args, "--", url], input=header, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                )
                if result.returncode:
                    raise CorpusError(f"Shader corpus download failed (curl exit {result.returncode}).")
            extract(archive, root, allow_zip=not encoded)

        files = sorted(p for p in root.rglob("*.cdxil") if p.is_file())
        if not files:
            raise CorpusError("Shader corpus archive contains no .cdxil files.")
        pairs = root / "pairs.txt"
        if not pairs.exists():
            matches = [[p.relative_to(root).as_posix() for p in files if p.name == name] for name in PAIR]
            if all(matches):
                if any(len(paths) != 1 or any(c.isspace() or c == "#" for c in paths[0]) for paths in matches):
                    raise CorpusError("Cannot infer crash-pair paths; provide an explicit pairs.txt.")
                pairs.write_text(" ".join(paths[0] for paths in matches) + "\n", encoding="utf-8")
        with Path(env["GITHUB_ENV"]).open("a", encoding="utf-8", newline="\n") as out:
            out.write(f"LARP_SHADER_CORPUS_DIR={root}\n")
            baseline = root / "baseline.json"
            if baseline.is_file():
                out.write(f"LARP_SHADER_CORPUS_BASELINE={baseline}\n")
    except BaseException:
        shutil.rmtree(root)
        raise
    print(f"Prepared private shader corpus ({len(files)} .cdxil files).")


if __name__ == "__main__":
    try:
        prepare(os.environ)
    except CorpusError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
    except (ValueError, EOFError, tarfile.TarError, zipfile.BadZipFile, OSError) as error:
        # Do not emit untrusted archive metadata or download credentials in CI logs.
        print(f"Could not prepare the private shader corpus ({type(error).__name__}).", file=sys.stderr)
        sys.exit(1)
