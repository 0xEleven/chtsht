# chtsht

A fast, calm, offline-first CLI & TUI cybersecurity knowledge engine, technique handbook, command launcher, and real-time search reader built in Rust.

## Highlights

- **44,000+ offline guides, techniques, commands & CTF writeups** indexed into bundled SQLite FTS5 with **Google-style multi-stage ranking** (exact phrase/title boost + `Okapi BM25F` + security concept synonyms + relaxed quorum OR fallback + `Damerau-Levenshtein` typo tolerance + `Reciprocal Rank Fusion`, returning up to 300 local matches + 30–40 Web Live results).
- **HTB-Style Guided Mode (`G`) — Learn Without Spoilers:** Press **`G`** on any HTB box, CTF writeup (local or Web Live), or technique guide to hide the full writeup and solve it step-by-step through progressive checkpoints (**Recon → Enumeration → Foothold → PrivEsc → Mastery**) with answer verification, 3-tier hints (`Ctrl+H`), explicit single-step reveal (`Ctrl+R`), methodology takeaways, and persistent progress.
- **Technique + Tool + Documentation sources out of the box:**
  - **Techniques & Handbooks:** MITRE ATT&CK Enterprise, HackTricks, HackTricks Cloud, PayloadsAllTheThings, InternalAllTheThings, The Hacker Recipes, OWASP WSTG / CheatSheetSeries / API Security / MASTG, Trail of Bits Testing Handbook, ir0nstone Cybersec Notes, RedTeaming Tactics (ired.team), Atomic Red Team, PortSwigger Academy.
  - **Commands & Living-off-the-Land:** `arsenal-ng` (254 tools / 3,000+ commands with `{{arg|default}}` auto-fill), GTFOBins, LOLBAS, LOOBins, LOLDrivers, HijackLibs, WADComs.
  - **CTF & Learning Platforms:** `ctfsearch.com` dataset (`year:` / `type:` filtering across 25,000+ CTFtime writeups), CryptoHack CryptoBook, pwn.college Dojos, CTF-Wiki, Nightmare, how2heap, Crypton, 0xdf cheatsheets & HTB writeups.
  - **Developer & CLI Docs:** Devhints, Pure Bash Bible, tldr-pages, cheat/cheatsheets, The Book of Secret Knowledge.
- **Real-Time Live Web Search + Auto-Indexing:** Every normal search automatically displays offline guides alongside a dedicated **`Web Live`** pane at the bottom featuring **`[Tavily]`**, **`[Reddit]`** (with native thread + comment reader), **`[X]`**, **`[0xdf]`**, **`[Wiki]`**, **`[DDG]`**, and **`[GitHub]`**, fused with RRF and cached in an LRU cache. Opening any live hit fetches clean Markdown + images and auto-indexes it offline.
- **ADHD-Friendly, Low-Clutter TUI:**
  - Google-style centered Home search screen with silent background sync (6h cooldown + `--offline` mode).
  - **Zen Focus Mode (`f`)**: hides sidebars and centers prose in a calm 98-column reading view.
  - **4 eye-friendly CLI themes (`T`)**: Tokyo Night, Catppuccin Mocha, Gruvbox Dark, Nord.
  - **Full mouse controls**: click any code block to copy with variable substitution, click **TOC anchors (`↓`)** to jump straight to that section, click **relative doc links (`→`)** to open linked repo guides, click **external references (`↗`)** to open in browser (right-click to fetch inside `chtsht`), click chips/topics/results/Web Live/outline/bookmarks, hover-aware scrolling.
  - **In-document search (`Ctrl+F`, `n`/`N`)**, **Document Outline (`t`)**, **Bookmarks (`b`/`B`)**, and **Built-in Help (`?`)**.
  - **Full CommonMark + GFM + Inline Images**: syntax-highlighted code blocks (`syntect`), column-aligned Unicode tables, ordered & nested lists, strikethrough, task lists, GitHub/Obsidian callouts (`> [!NOTE]`, `> [!WARNING]`, …), plus **inline terminal image rendering** (`ratatui-image` auto-detecting Kitty, Ghostty, WezTerm, iTerm2, Sixel, or Halfblocks) with a full-resolution **Image Lightbox (`i`)** and offline disk caching.
  - **Self-Updating (`chtsht update`)**: in-place SHA-256 verified upgrades from GitHub Releases (no re-cloning required) with automatic built-in source merging and silent 24h update badge in the TUI.
- **Fast Deep Git Sync:** Full deep blobless clones (`--filter=blob:none`, skipping binary/media bloat) + 54-byte Git Protocol v2 `ls-refs HEAD` pre-check so up-to-date repos spawn zero `git` processes.

## Installation & Updating

### Quick Install / Upgrade (No Clone or Rust Required)

```bash
curl -fsSL https://raw.githubusercontent.com/0xEleven/chtsht/main/install.sh | sh
```

Once installed, upgrade anytime in-place without re-cloning:

```bash
chtsht update              # Download & verify latest GitHub Release binary
chtsht update --check      # Check if a newer release is available
chtsht update --from-source # Rebuild latest directly via cargo (no clone needed)
```

### Install via Cargo

```bash
cargo install --git https://github.com/0xEleven/chtsht.git --locked
```

### Build from Source

```bash
git clone https://github.com/0xEleven/chtsht.git
cd chtsht
cargo build --release
install -m 755 target/release/chtsht ~/.local/bin/chtsht
```

### Sharp Terminal Images Note

`chtsht` automatically renders Markdown & HTML images inline using the highest-resolution protocol your terminal supports:
- **Full native pixel clarity:** Kitty, Ghostty, WezTerm, iTerm2, Foot, Konsole (inside `tmux`, enable `set -g allow-passthrough on`).
- **Universal fallback:** Unicode halfblocks on other terminals, plus press **`i`** (or click any image) to zoom and **`o`** to open in your system image viewer. Press **`I`** to toggle inline previews on/off.

## Quick Start

```bash
# Launch the interactive TUI (auto-initializes ~/.config/chtsht)
chtsht

# Pure offline mode (labs / exams / air-gapped environments)
chtsht --offline

# Sync all configured sources (or a single category/repo)
chtsht sync
chtsht sync --category techniques
chtsht sync --repo arsenal-ng

# Crawl configured RSS/sitemap sources (0xdf cheatsheets, CTFtime, PortSwigger)
chtsht crawl --source 0xdf-cheatsheets

# Search or print guides directly from the CLI
chtsht search "sqli"
chtsht search "cat:ctf-writeups year:2024 type:pwn heap"
chtsht search --web "wiki kerberos"
chtsht show "kerberoast"

# Diagnostics, self-update & database maintenance
chtsht update
chtsht sources list
chtsht sources merge-defaults
chtsht doctor
chtsht db optimize
```

## Keybindings & Mouse Controls

| Input | Action |
|---|---|
| `/` | Focus search bar |
| `H` / `Esc` | Return to centered Home search |
| `f` | Toggle Zen Focus reader (centered column) |
| `Ctrl+F`, `n` / `N` | Search inside active document (next / previous match) |
| `t` | Open Document Outline (jump to heading) |
| `G` | Launch **HTB-Style Guided Mode** (zero-spoiler Q&A checkpoints) |
| `y` / **Click code block** | Copy command with `vars.toml` & `{{arg\|default}}` filled |
| `i` / **Click image** | Open full-resolution Image Lightbox (`I` toggles inline images) |
| `o` / **Click link (`↗`)** | Open reference in browser (**Right-click** fetches in-app) |
| `b` / `B` | Toggle bookmark / Open Bookmarks |
| `v` | Edit runtime variables (`HOST`, `LHOST`, `USER`, `DOMAIN`, …) |
| `Ctrl+G` | Dedicated live web search (`wiki <q>` or `0xdf <q>` to scope) |
| `T` | Cycle CLI theme (Tokyo Night / Catppuccin / Gruvbox / Nord) |
| `S` / `C` / `w` | Sync repos / Crawl feeds / Fetch URL |
| `?` | Show built-in shortcuts & search operators |

## Search Operators

- `cat:<category>` — filter by category (`techniques`, `hacktricks`, `web`, `ad`, `privesc`, `commands`, `ctf-writeups`, `pwn`, `crypto`, `learning`, `docs`, `cli`, `cloud`, `mobile`, `redteam`)
- `repo:<name>` — filter by source repo (`hacktricks`, `arsenal-ng`, `mitre-attack`, `ctfsearch`, `0xdf-cheatsheets`, `cryptohack-book`, …)
- `year:<YYYY>` & `type:<type>` — `ctfsearch.com`-style filtering (e.g. `year:2024 type:pwn heap`)
- `tavily <q>` / `reddit <q>` / `r/<sub> <q>` / `x <q>` / `wiki <q>` / `0xdf <q>` — scope live search to a single source (or just search normally for all of them at once)
- Automatic abbreviation expansion: `sqli`, `privesc`, `xss`, `lfi`, `rfi`, `rce`, `ssrf`, `ssti`, `xxe`, `csrf`, `idor`, `revshell`, `adcs`, `bof`, `rop`, `jwt`, `cmdi`, `deser`

## Customizing Sources & Live Search APIs

Edit `~/.config/chtsht/repos.toml` to add any Git repo (`[[repos]]`) or local Markdown/Obsidian notes directory (`[[local]]`), and `~/.config/chtsht/vars.toml` for runtime command placeholders.

To enable **Tavily** full-web live search, either export `TAVILY_API_KEY` or save it to `~/.config/chtsht/secrets.toml` (`chmod 600`):

```toml
tavily_api_key = "tvly-..."
```

## License

Apache-2.0 — see [LICENSE](LICENSE).
