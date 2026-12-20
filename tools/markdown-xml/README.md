# Markdown without XML-forbidden characters

GitHub builds the `releases.atom` feed from the release notes. XML 1.0 allows
only tab, LF and CR of the C0 control characters (0x00 to 0x1F), and not
U+FFFE or U+FFFF, so one such character in a release body makes the whole
feed invalid, and strict feed readers refuse it (larpcity/larp#4971: a form feed, 0x0C,
where the `\f` of `bin\fsr` was meant). Needs Python 3.9 or newer.

    python check_markdown_xml.py              # every tracked *.md file
    python check_markdown_xml.py a.md b.md    # the files named
    python check_markdown_xml.py - < notes    # text on stdin
    python -m unittest

Each character found is printed as a GitHub annotation with its line and
column, and the exit code is 1.

- The Hygiene job of the `CI` workflow checks the tracked Markdown files.
- The `Release notes` workflow checks a release's body when it is published or
  edited. It runs after the release is out, so it finds a bad body rather than
  keeping it out of the feed; the fix is an edit of the release. A release
  event runs the workflow file of the tagged commit, so it only checks
  releases tagged on a commit that has `release-notes.yml`.

To check a release by hand, such as one tagged before that, set `tag` to its
tag. The `&&` runs the check only when `gh` fetched the body, so a mistyped or
missing tag stops at `release not found` with a nonzero exit code; piped
straight into the check, it would leave the check empty input to pass:

    tag=v1.4-rc.2
    gh release view "$tag" -R larpcitybackup/larp --json body --jq .body > release-body.txt &&
      python check_markdown_xml.py - < release-body.txt
