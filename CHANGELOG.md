# Changelog

Write what changed below "Unreleased". The release workflow turns it into the notes of the next release.

## Unreleased

## 0.1.1 (2026-12-31)

- Homebrew installs a ready-made build on Macs with Apple silicon and macOS 15 or later, so you no longer wait for it to compile.
- Searching no longer stops working when a file name goes on with a letter such as "ب", "é" or "–" right after what you typed.
- With a mistake in the settings file, Fnd starts with the default settings and says what is wrong. It did not start before.

## 0.1.0 (2026-12-31)

The first release of Fnd, a keyboard-first file search for macOS 14 and later.

```sh
brew install amir-habibvand/tap/fnd
fnd start
```

Press Control-Shift-F, type part of a name, and open the file with Return. Press Tab to search inside files, or in PDFs and images after Fnd has read them.

This is an early version. Please report problems under Issues.
