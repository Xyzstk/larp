"""Focused tests for capture discovery without requiring Pillow."""
from pathlib import Path
import tempfile
import unittest

import compare_frames


class FrameIndexTests(unittest.TestCase):
    def test_discovers_nested_pngs_and_ignores_other_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            nested = root / "scene" / "frames"
            nested.mkdir(parents=True)
            (nested / "001.PNG").touch()
            (nested / "notes.txt").touch()
            (root / "002.png").touch()

            frames = compare_frames.frames_in(root)

            self.assertEqual(set(frames), {Path("scene/frames/001.PNG"), Path("002.png")})
            self.assertEqual(frames[Path("002.png")], root / "002.png")

    def test_ignores_empty_source_marked_subdirectory(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            nested = root / "notes" / "nested"
            nested.mkdir(parents=True)
            (nested / ".larp-root").touch()
            (nested / "README.md").touch()
            (root / "001.png").touch()

            frames = compare_frames.frames_in(root)

            self.assertEqual(set(frames), {Path("001.png")})

    def test_rejects_source_marker_in_nested_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            nested = root / "capture" / "nested"
            nested.mkdir(parents=True)
            (nested / ".larp-root").touch()
            (nested / "001.png").touch()

            with self.assertRaisesRegex(ValueError, "outside the source tree"):
                compare_frames.frames_in(root)

    def test_does_not_follow_directory_symlinks(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "capture"
            outside = Path(temporary) / "outside"
            root.mkdir()
            outside.mkdir()
            (outside / "hidden.png").touch()
            link = root / "linked"
            try:
                link.symlink_to(outside, target_is_directory=True)
            except (OSError, NotImplementedError):
                self.skipTest("directory symlinks are unavailable")

            self.assertEqual(compare_frames.frames_in(root), {})


if __name__ == "__main__":
    unittest.main()
