import base64
import io
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from prepare_shader_corpus import CorpusError, PAIR, prepare


SECRET_PARTS = ("LARP_SHADER_CORPUS_TAR_GZ_B64", "LARP_SHADER_CORPUS_TAR_GZ_B64_2")


def encode_tar(files):
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode="w:gz") as bundle:
        for name, data in files.items():
            member = tarfile.TarInfo(name)
            member.size = len(data)
            bundle.addfile(member, io.BytesIO(data))
    return base64.b64encode(archive.getvalue()).decode()


class PrepareShaderCorpusTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.temp = Path(scratch.name)
        self.root = self.temp / "shader-corpus"
        self.github_env = self.temp / "github_env"
        self.env = {"RUNNER_TEMP": str(self.temp), "GITHUB_ENV": str(self.github_env)}

    def set_archive_secrets(self, files):
        encoded = encode_tar(files)
        middle = len(encoded) // 2
        self.env.update(zip(SECRET_PARTS, (encoded[:middle] + "\n", encoded[middle:] + "\r\n")))

    def test_unconfigured(self):
        prepare(self.env)
        self.assertFalse(self.root.exists())
        self.assertFalse(self.github_env.exists())

    def test_single_archive_secret(self):
        self.env[SECRET_PARTS[0]] = encode_tar({PAIR[0]: b"mesh"}) + "\n"
        prepare(self.env)
        self.assertEqual((self.root / PAIR[0]).read_bytes(), b"mesh")
        self.assertEqual(self.github_env.read_text().splitlines(), [f"LARP_SHADER_CORPUS_DIR={self.root}"])

    def test_truncated_single_archive_secret_fails(self):
        encoded = encode_tar({PAIR[0]: b"mesh"})
        missing_trailer = base64.b64encode(base64.b64decode(encoded)[:-8]).decode()
        for incomplete in (encoded[:len(encoded) // 8 * 4], missing_trailer):
            with self.subTest(characters=len(incomplete)):
                self.env[SECRET_PARTS[0]] = incomplete
                with self.assertRaises((tarfile.TarError, EOFError)):
                    prepare(self.env)
                self.assertFalse(self.root.exists())
                self.assertFalse(self.github_env.exists())

    def test_second_secret_without_first_fails(self):
        self.env[SECRET_PARTS[1]] = "incomplete\n"
        with self.assertRaisesRegex(
            CorpusError, r"^LARP_SHADER_CORPUS_TAR_GZ_B64_2 is set without LARP_SHADER_CORPUS_TAR_GZ_B64\.$",
        ):
            prepare(self.env)
        self.assertFalse(self.root.exists())
        self.assertFalse(self.github_env.exists())

    def test_secret_takes_precedence_and_pairs_nested_shaders(self):
        mesh = f"nested/{PAIR[0]}"
        self.set_archive_secrets({
            f"./{mesh}": b"mesh", PAIR[1]: b"pixel", "baseline.json": b"{}",
            "ignored.dxil": b"not replayed",
        })
        self.env["LARP_SHADER_CORPUS_URL"] = "https://example.invalid/corpus.zip"
        with patch("subprocess.run") as run:
            prepare(self.env)
        run.assert_not_called()
        self.assertEqual((self.root / mesh).read_bytes(), b"mesh")
        self.assertEqual((self.root / PAIR[1]).read_bytes(), b"pixel")
        self.assertEqual((self.root / "pairs.txt").read_text(), f"{mesh} {PAIR[1]}\n")
        self.assertFalse((self.root / "ignored.dxil").exists())
        self.assertEqual(self.github_env.read_text().splitlines(), [
            f"LARP_SHADER_CORPUS_DIR={self.root}",
            f"LARP_SHADER_CORPUS_BASELINE={self.root / 'baseline.json'}",
        ])

    def test_downloaded_zip_preserves_pairs_and_passes_bearer_header_via_stdin(self):
        self.env["LARP_SHADER_CORPUS_URL"] = "https://example.invalid/corpus.zip"
        self.env["LARP_SHADER_CORPUS_TOKEN"] = "fixture-token"

        def curl(args, *, input, stdout, stderr):
            self.assertNotIn("fixture-token", args)
            self.assertEqual(input, b"Authorization: Bearer fixture-token\n")
            self.assertIs(stdout, subprocess.DEVNULL)
            self.assertIs(stderr, subprocess.DEVNULL)
            with zipfile.ZipFile(args[args.index("--output") + 1], "w") as bundle:
                bundle.writestr(PAIR[0], b"mesh")
                bundle.writestr(PAIR[1], b"pixel")
                bundle.writestr("pairs.txt", "# explicit pairs\n")
            return subprocess.CompletedProcess(args, 0)

        with patch("subprocess.run", side_effect=curl):
            prepare(self.env)
        self.assertEqual((self.root / "pairs.txt").read_text(), "# explicit pairs\n")
        self.assertEqual(self.github_env.read_text().splitlines(), [f"LARP_SHADER_CORPUS_DIR={self.root}"])

    def test_rejects_empty_or_traversing_archive(self):
        for files, message in (({"ignore.dxil": b"ignored"}, "no .cdxil"),
                               ({"../outside.cdxil": b"outside"}, "Invalid path")):
            with self.subTest(message=message):
                self.set_archive_secrets(files)
                with self.assertRaisesRegex(CorpusError, message):
                    prepare(self.env)
                self.assertFalse(self.root.exists())
                self.assertFalse((self.temp / "outside.cdxil").exists())
                self.assertFalse(self.github_env.exists())
