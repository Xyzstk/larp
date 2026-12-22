"""Tests of the input-table tools on small made-up inputs (no file of the title)."""

import contextlib
import hashlib
import io
import shlex
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import action_names_check
import context_tables
import namehash
from namehash import joaat

# The made-up inputs live in fixtures/, so the README's first run uses the same files.
HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"
CONTEXTS_XML = (FIXTURES / "contexts.xml").read_text(encoding="utf-8")
UI_XML = (FIXTURES / "ui.xml").read_text(encoding="utf-8")
KEY_TABLE = (FIXTURES / "keymap_default.tsv").read_text(encoding="utf-8")


class ContextTables(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        d = Path(self.dir.name)
        (d / "ctx.xml").write_text(CONTEXTS_XML, encoding="utf-8")
        (d / "ui.xml").write_text(UI_XML, encoding="utf-8")
        (d / "keys.tsv").write_text(KEY_TABLE, encoding="utf-8")
        (d / "names.txt").write_text("OnFoot GameMenu SocialClubFeed\n", encoding="utf-8")
        self.d = d

    def tearDown(self):
        self.dir.cleanup()

    def run_tool(self, *extra):
        out = self.d / "out"
        out.mkdir(exist_ok=True)
        args = ["--contexts", str(self.d / "ctx.xml"), "--ui", str(self.d / "ui.xml"), "--out", str(out)]
        status = context_tables.main(args + [str(x) for x in extra])
        table = out / "keymap_context_actions.tsv"
        return status, table.read_text(encoding="utf-8") if table.exists() else ""

    def rows(self, text):
        return [line.split("\t") for line in text.splitlines() if not line.startswith("#")]

    def test_own_actions_are_actions_and_allowed_minus_disallowed(self):
        _, text = self.run_tool("--names", self.d / "names.txt")
        first = self.rows(text)[0]
        self.assertEqual(first[1], "OnFoot")
        self.assertEqual(first[4], f"{joaat('INPUT_JUMP'):08X},{joaat('INPUT_CANCEL'):08X}")

    def test_every_context_without_a_key_table(self):
        _, text = self.run_tool()
        self.assertEqual(len(self.rows(text)), 4)
        self.assertIn("every context", text.splitlines()[1])

    def test_key_table_keeps_its_actions_and_game_menu(self):
        _, text = self.run_tool("--key-table", self.d / "keys.tsv", "--names", self.d / "names.txt")
        rows = self.rows(text)
        # 0x22222222 owns only an action outside the key table: left out. 0x33333333 has no
        # action but is in GameMenu: kept, with its group's name.
        self.assertEqual([r[0] for r in rows], [f"{joaat('OnFoot'):08X}", "33333333", "5DA5A7EB"])
        self.assertEqual(rows[1][3], "GameMenu")

    def test_no_line_ends_in_a_tab(self):
        # 0x33333333 owns no action: its row ends after the group's name, with no tab.
        _, text = self.run_tool("--key-table", self.d / "keys.tsv", "--names", self.d / "names.txt")
        self.assertFalse([line for line in text.splitlines() if line.endswith("\t")])
        row = [r for r in self.rows(text) if r[0] == "33333333"][0]
        self.assertEqual(row, ["33333333", "", f"{joaat('GameMenu'):08X}", "GameMenu"])

    def test_brand_names_are_left_out(self):
        _, text = self.run_tool("--names", self.d / "names.txt")
        brand = [r for r in self.rows(text) if r[0] == "5DA5A7EB"][0]
        self.assertEqual(brand[1], "")

    def test_ui_menus_keep_only_simple_menus_that_free_the_mouse(self):
        self.run_tool()
        text = (self.d / "out" / "keymap_ui_menu_contexts.tsv").read_text(encoding="utf-8")
        self.assertEqual(self.rows(text), [[f"{joaat('ShopMenu'):08X}", "ShopMenu", "1"]])

    def test_check_reports_a_difference(self):
        self.assertEqual(self.run_tool()[0], 0)
        self.assertEqual(self.run_tool("--check")[0], 0)
        (self.d / "out" / "keymap_context_actions.tsv").write_text("# edited\n", encoding="utf-8")
        self.assertEqual(self.run_tool("--check")[0], 1)

    def test_bad_root_is_bad_input(self):
        (self.d / "ctx.xml").write_text("<other/>", encoding="utf-8")
        self.assertEqual(self.run_tool()[0], 2)

    def test_a_ui_file_with_another_root_is_refused(self):
        # Same Resources and items as the collection, under another root: not the UI's
        # input-context collection, so nothing is written.
        other = UI_XML.replace("rage__fwuiInputContextCollection", "rage__SomeOtherCollection")
        (self.d / "ui.xml").write_text(other, encoding="utf-8")
        status, _ = self.run_tool()
        self.assertEqual(status, 2)
        self.assertFalse((self.d / "out" / "keymap_ui_menu_contexts.tsv").exists())

    def test_check_reports_a_missing_table(self):
        # A tree without the tables (current main): the comparison runs and says MISSING.
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status, _ = self.run_tool("--key-table", self.d / "keys.tsv", "--check")
        self.assertEqual(status, 1)
        self.assertIn("keymap_context_actions.tsv: MISSING", out.getvalue())
        self.assertFalse(list((self.d / "out").iterdir()))

    def test_existing_tables_are_not_replaced_without_force_and_a_key_table(self):
        out = self.d / "out"
        out.mkdir()
        tables = [out / "keymap_context_actions.tsv", out / "keymap_ui_menu_contexts.tsv"]
        for table in tables:
            table.write_bytes(b"# tracked\n")
        for extra in [(), ("--key-table", self.d / "keys.tsv"), ("--force",)]:
            with self.subTest(extra=extra), contextlib.redirect_stderr(io.StringIO()) as err:
                status, _ = self.run_tool(*extra)
                self.assertEqual(status, 2)
                self.assertIn("nothing written", err.getvalue())
                self.assertEqual([t.read_bytes() for t in tables], [b"# tracked\n"] * 2)
        # One table there is enough to refuse: the other is not written either.
        tables[0].unlink()
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(self.run_tool("--key-table", self.d / "keys.tsv")[0], 2)
        self.assertFalse(tables[0].exists())
        self.assertEqual(tables[1].read_bytes(), b"# tracked\n")
        # Asked for, with the filtered table: both are replaced.
        status, text = self.run_tool("--key-table", self.d / "keys.tsv", "--force")
        self.assertEqual(status, 0)
        self.assertEqual(len(self.rows(text)), 3)
        self.assertNotEqual(tables[1].read_bytes(), b"# tracked\n")

    def test_a_missing_names_file_is_bad_input(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            status, _ = self.run_tool("--names", self.d / "absent.tsv", "--check")
        self.assertEqual(status, 2)
        self.assertIn("--names is optional", err.getvalue())


def readme_first_run():
    """The first-run block of README.md: each command with the lines it prints and its exit
    code, as written under it (``# ...`` and ``# exit N``)."""
    text = (HERE / "README.md").read_text(encoding="utf-8")
    block = text.split("<!-- first-run: begin -->\n")[1].split("<!-- first-run: end -->")[0]
    steps = []
    for line in block.splitlines():
        line = line.strip()
        if line.startswith("# exit "):
            steps[-1]["exit"] = int(line[len("# exit ") :])
        elif line.startswith("# "):
            steps[-1]["prints"].append(line[2:])
        elif line:
            steps.append({"command": line, "prints": [], "exit": None})
    return steps


class ReadmeFirstRun(unittest.TestCase):
    """Runs the README's first run as written: generate into an empty scratch directory without
    --names, check it (exit 0), change one row, check again (exit 1)."""

    def test_the_readme_first_run(self):
        steps = readme_first_run()
        variables = {}
        ran = []
        with tempfile.TemporaryDirectory() as tmp:
            for step in steps:
                command = step["command"]
                if command == "scratch=$(mktemp -d)":
                    variables["scratch"] = str(Path(tmp) / "scratch")
                    Path(variables["scratch"]).mkdir()
                    continue
                if "=" in command.split()[0] and command.split("=", 1)[1].startswith('"'):
                    name, value = command.split("=", 1)
                    variables[name] = shlex.split(value)[0]
                    continue
                for name, value in variables.items():
                    command = command.replace(f'"${name}"', shlex.quote(value)).replace(f"${name}", value)
                argv = shlex.split(command)
                self.assertEqual(argv[0], "python", command)
                if argv[1] == "context_tables.py" and "--check" not in argv:
                    self.assertFalse(list(Path(variables["scratch"]).iterdir()), "scratch is not empty")
                    self.assertNotIn("--names", argv)
                done = subprocess.run(
                    [sys.executable] + argv[1:], cwd=HERE, capture_output=True, text=True
                )
                with self.subTest(command=step["command"]):
                    self.assertEqual(done.stdout.splitlines(), step["prints"], done.stderr)
                    self.assertEqual(done.returncode, step["exit"], done.stderr)
                ran.append(done.returncode)
        # Generation, a successful check, the edit, and the check that sees the edited row.
        self.assertEqual(ran, [0, 0, 0, 1])


# The layout of build 1.0.2.1, used by the made-up images below at the same addresses.
LAYOUT = action_names_check.KNOWN_BUILDS[
    "e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993"
][1]
RVAS = f"{LAYOUT.enum_rva:#x},{LAYOUT.lower_rva:#x},{LAYOUT.count}"


def tiny_pe(names):
    """A made-up PE image with one section holding the two tables at build 1.0.2.1's RVAs:
    a plausible layout, but not that build's executable (its SHA-256 differs)."""
    base = 0x618E000
    raw = 0x400
    size = 0x4000
    image = bytearray(raw + size)
    image[:2] = b"MZ"
    struct.pack_into("<I", image, 0x3C, 0x80)
    image[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<H", image, 0x80 + 6, 1)
    struct.pack_into("<H", image, 0x80 + 20, 0)
    struct.pack_into("<IIII", image, 0x80 + 24 + 8, size, base, size, raw)
    for i in range(LAYOUT.count):
        name = names[i] if i < len(names) else f"X{i}"
        enum = raw + LAYOUT.enum_rva - base + 12 * i
        lower = raw + LAYOUT.lower_rva - base + 4 * i
        struct.pack_into("<IiI", image, enum, action_names_check.joaat(name, False), i, 0)
        struct.pack_into("<I", image, lower, action_names_check.joaat(name))
    return bytes(image)


class ActionNames(unittest.TestCase):
    def test_joaat_is_the_titles(self):
        self.assertEqual(joaat("GameMenu"), 0x0F1B373C)
        self.assertEqual(joaat("INPUT_PREV_CAMERA"), 0x098C0832)

    def test_both_scripts_share_one_hash_with_both_case_modes(self):
        # One helper for both scripts (namehash.py), as the Rust side has one module.
        self.assertIs(context_tables.joaat, namehash.joaat)
        self.assertIs(action_names_check.joaat, namehash.joaat)
        # Folded: the case of the name does not matter.
        self.assertEqual(joaat("gamemenu"), joaat("GameMenu"))
        self.assertEqual(joaat("GAMEMENU", ignore_case=True), 0x0F1B373C)
        # As written: the case matters, and an all-lower name hashes as the folded one.
        self.assertNotEqual(joaat("GameMenu", ignore_case=False), joaat("GameMenu"))
        self.assertEqual(joaat("gamemenu", ignore_case=False), joaat("GameMenu"))

    def test_only_ascii_is_folded_as_on_the_rust_side(self):
        # U+00C9 then "A": UTF-8 C3 89 41. namehash.rs folds ASCII bytes only -> C3 89 61.
        self.assertEqual(joaat("\u00c9A"), 0x9E559462)
        self.assertEqual(joaat("\u00c9a"), 0x9E559462)
        # The non-ASCII letter keeps its case: lower-case U+00E9 is another name.
        self.assertNotEqual(joaat("\u00e9a"), joaat("\u00c9a"))
        # As written, nothing is folded.
        self.assertNotEqual(joaat("\u00c9A", ignore_case=False), joaat("\u00c9A"))
        self.assertEqual(joaat("\u00c9a", ignore_case=False), 0x9E559462)

    def test_a_written_hash_must_fit_32_bits(self):
        self.assertEqual(context_tables.hash_of("0xFFFFFFFF"), 0xFFFFFFFF)
        self.assertEqual(context_tables.hash_of("hash_0F1B373C"), 0x0F1B373C)
        with self.assertRaises(context_tables.BadInput):
            context_tables.hash_of("0x100000000")
        with self.assertRaises(context_tables.BadInput):
            context_tables.hash_of("hash_1FFFFFFFF")

    def run_check(self, exe_names, source_names, *extra):
        with tempfile.TemporaryDirectory() as d:
            exe = Path(d) / "title.exe"
            exe.write_bytes(tiny_pe(exe_names))
            src = Path(d) / "actionnames.rs"
            body = ", ".join(f'"{n}"' for n in source_names)
            src.write_text(f"const ACTIONS: [&str; {len(source_names)}] = [{body}];\n", encoding="utf-8")
            args = ["--exe", str(exe), "--source", str(src)] + list(extra)
            return action_names_check.main(args)

    def test_names_pass_both_hashes(self):
        self.assertEqual(self.run_check(["INPUT_A", "INPUT_B"], ["INPUT_A", "INPUT_B"], "--build-rvas", RVAS), 0)

    def test_wrong_case_fails_the_written_hash(self):
        self.assertEqual(self.run_check(["INPUT_A"], ["input_a"], "--build-rvas", RVAS), 1)

    def test_unknown_name_fails(self):
        self.assertEqual(self.run_check(["INPUT_A"], ["INPUT_Z"], "--build-rvas", RVAS), 1)

    def test_an_unknown_build_is_refused(self):
        # The tables are where build 1.0.2.1 has them and every name would pass, but the image
        # is not that build: without --build-rvas nothing is read.
        self.assertEqual(self.run_check(["INPUT_A"], ["INPUT_A"]), 2)

    def test_a_wrong_expected_sha256_is_refused(self):
        wrong = "0" * 64
        self.assertEqual(self.run_check(["INPUT_A"], ["INPUT_A"], "--expect-sha256", wrong, "--build-rvas", RVAS), 2)

    def test_the_expected_sha256_is_accepted(self):
        image = tiny_pe(["INPUT_A"])
        digest = hashlib.sha256(image).hexdigest()
        self.assertEqual(self.run_check(["INPUT_A"], ["INPUT_A"], "--expect-sha256", digest, "--build-rvas", RVAS), 0)

    def test_the_known_build_is_recognised(self):
        sha = next(iter(action_names_check.KNOWN_BUILDS))
        build, layout = action_names_check.choose_layout(sha, None, None)
        self.assertEqual((build, layout), ("1.0.2.1", LAYOUT))

    def test_an_empty_name_list_is_bad_input(self):
        # A known layout and a readable image, but nothing to check: not a pass.
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(self.run_check(["INPUT_A"], [], "--build-rvas", RVAS), 2)
        self.assertIn("ACTIONS array is empty", err.getvalue())

    def test_bad_build_rvas_are_bad_input(self):
        self.assertEqual(self.run_check(["INPUT_A"], ["INPUT_A"], "--build-rvas", "0x10,0x20"), 2)


if __name__ == "__main__":
    unittest.main()
