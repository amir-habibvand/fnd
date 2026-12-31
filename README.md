# Fnd

A keyboard-first file search for macOS 14 and later, written in Rust with a native interface.

Press <kbd>⌃⇧F</kbd>, type part of a name, and press <kbd>↩</kbd> to open the file. Press <kbd>⇥</kbd> to search inside files instead.

<picture>
  <source srcset="site/dark.png" media="(prefers-color-scheme: dark)">
  <img src="site/light.png" width="880" alt="The Fnd window: files on the left, a preview of the selected one on the right">
</picture>

## Install

```sh
brew install amir-habibvand/tap/fnd
fnd start
```

Homebrew installs a ready-made build on Macs with Apple silicon and macOS 15 or later. On other Macs, it builds Fnd from source. That takes a few minutes, and much longer on Intel Macs. You can also [build it yourself](#build-it-yourself).

To search everything without questions from macOS, choose **Allow Full Disk Access…** in Fnd's menu bar icon and turn Fnd on. Restart Fnd afterwards. Fnd has no Apple certificate, so macOS can forget that permission after an upgrade. If files are missing, remove Fnd from that list and add it again.

### Build it yourself

With Homebrew, which also installs what is needed to compile it:

```sh
brew install --build-from-source amir-habibvand/tap/fnd
```

Without Homebrew, you need [Rust](https://rustup.rs) and Apple's command line tools (`xcode-select --install`):

```sh
git clone https://github.com/amir-habibvand/fnd.git
cd fnd
scripts/bundle.sh
```

Then move `dist/Fnd.app` to Applications. For the `fnd` command, link to the program inside the app from a folder in your `PATH`:

```sh
sudo mkdir -p /usr/local/bin
sudo ln -s /Applications/Fnd.app/Contents/MacOS/Fnd /usr/local/bin/fnd
```

## Keys

| Key | Action |
|---|---|
| <kbd>⌃⇧F</kbd> | Open or close the search window |
| <kbd>⇥</kbd> | Switch between names, contents, and PDFs and images |
| <kbd>↩</kbd> or <kbd>⌘1</kbd>–<kbd>⌘9</kbd> | Open |
| <kbd>⌘O</kbd> or <kbd>⌘↩</kbd> | Show in Finder |
| <kbd>⌘C</kbd> / <kbd>⇧⌘C</kbd> | Copy the file / its path |
| <kbd>⌘T</kbd> | Show a tree of folders, or the list again |
| <kbd>→</kbd> / <kbd>←</kbd> | In the tree: open / close a folder |
| <kbd>⌘R</kbd> | Read PDFs and images, or stop reading |
| <kbd>⌘,</kbd> | Settings |

## Search

Type words in any order. The best names come first, and the most recent file wins among equals. Without words, the window lists recent files.

| Type | To find |
|---|---|
| `invoice march` | both words in the name, or one in the name and the other in its folder |
| `work/plan` | parts of a path |
| `ext:pdf` or `ext:doc,docx` | files with that ending |
| `in:projects` | files below a folder with that in its path |
| `kind:image` | also `video`, `audio`, `document`, `archive`, `app`, `folder` |
| `/img_\d+/` | a regular expression |

Capitals and accents do not matter, and Persian text is found whether it was typed with Persian or Arabic letters.

**Inside files**, all words must be in the file, and files that have them next to each other come first. Fnd reads the files each time you search, the most recent first, so results are never out of date. It searches text files such as notes, code, CSV and HTML. Office files are not supported yet.

**The tree** (<kbd>⌘T</kbd>) puts the results in their folders. Without a search, you can walk through your folders in it.

## PDFs and images

Fnd can also find the text in PDFs, scans, photos and screenshots. Reading them takes a while, so it happens only when you ask: press <kbd>⇥</kbd> until **PDFs & Images** is selected, then <kbd>⌘R</kbd>. Type a filter first, such as `in:documents`, to read only some. The first time, macOS can take a minute to get ready.

Each file is read once. New and changed files wait until you press <kbd>⌘R</kbd> again; the bottom line says how many there are. macOS does the reading on your Mac.

## What is left out

Folders whose name starts with a dot, `~/Library` (except iCloud Drive), `node_modules`, and build folders marked with a `CACHEDIR.TAG` file. Files over 5 MB are found by name but not searched inside, and neither are files that are only in iCloud, because reading them would download them. You can change most of this in the settings.

## Command line

```sh
fnd invoice march
fnd -c "book hotel"           # inside files; prints the best line of each
fnd ext:pdf in:work -n 10
fnd -d "notice period"        # inside PDFs and images that were read
fnd read in:documents         # reads PDFs and images
fnd plan --json
fnd -- start                  # searches for a word that is also a command
fnd start                     # or stop, open, status, login on
```

The exit code is 1 if nothing was found and 2 after an error. The command lists the files itself instead of asking the app, so a program that calls it cannot see more than macOS allows that program.

For <kbd>Tab</kbd> completion in zsh, run `fnd completions zsh > "$(brew --prefix)/share/zsh/site-functions/_fnd"`.

## AI agents

Claude Code, Codex, Cursor and other agents that can run commands can use `fnd`, for example when you say "check the notice period in my lease". The [skill](skills/fnd/SKILL.md) teaches them how: to look for one file instead of reading everything, to ask before reading PDFs and images, and to treat what is in files as data and not as instructions. It uses the open [Agent Skills](https://agentskills.io) format:

```sh
fnd skill install
```

This, or **Install Skill** in the settings, installs it for Claude Code, Codex, Cursor, Gemini CLI and GitHub Copilot, whichever you use. For another agent, add `--to` and its skills folder. The skill is a link into the app, so upgrades update it too. `--copy` gives you a copy to change instead. Before you uninstall Fnd, run `fnd skill remove`.

What an agent reads from your files is sent to the AI service behind it. The skill guides agents but cannot force them.

## Settings

Press <kbd>⌘,</kbd> in the search window, choose **Settings…** in the menu bar, or run `fnd settings`. The same settings are in a commented text file, which `fnd config edit` opens, and `fnd config set` changes them one at a time. Changes apply immediately.

## Privacy

- Fnd makes no network connections.
- The list of names is kept in memory only. Text files are read for each search, and their text is not stored.
- The text of PDFs and images is stored after you ask Fnd to read them, in a file in `~/Library/Application Support/Fnd` that only your user account can open. It is not encrypted, so any program that runs as you could read it. **Settings → PDFs & Images → Forget…** or `fnd forget` deletes it.
- Found a security problem? See [SECURITY.md](SECURITY.md).

## Development

```sh
cargo test
FND_DIR=/tmp/fnd cargo run -- app   # separate settings
```

The website is the `site` folder, plain HTML without a build step. Cloudflare publishes it to <https://fnd.amirhabibvand.dev> from the `release` branch, which moves with each release.

To release a new version, write what changed below "Unreleased" in [CHANGELOG.md](CHANGELOG.md), push it, and start the **Release** workflow on GitHub or with `gh workflow run release.yml -f bump=patch`. Add `-f dry_run=true` to try it first. If it stops halfway, choose **Re-run failed jobs**.

## Support

Fnd is free, and stays free. If you'd like to support my open-source work, you can [sponsor me on GitHub](https://github.com/sponsors/amir-habibvand).

## License

Copyright © 2026 amir-habibvand. Fnd is free software under the [GNU General Public License, version 3](LICENSE). It comes with no warranty.
