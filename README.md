# chtsht

A fast, calm, offline-first CLI & TUI cybersecurity knowledge engine, technique handbook, command launcher, bug bounty report reader, and real-time search workspace built in Rust.

## Highlights

- **44,000+ offline guides, techniques, commands & CTF writeups** indexed into bundled SQLite FTS5 with **multi-stage ranking** (exact phrase/title boost + `Okapi BM25F` + security concept synonyms + relaxed quorum OR fallback + instant long-query fingerprint distillation + `Damerau-Levenshtein` typo tolerance + `Reciprocal Rank Fusion`, returning up to 300 local matches + 30–40 Web Live results).
- **15,300+ Publicly Disclosed HackerOne Reports (`[h1]`):** Live-indexed from [FortiSec's curated HackerOne dataset](https://reports.fortisec.co.uk/) (cached locally for `<50ms` search) with severity, bounty, weakness, PoC flags, CVEs, upvotes, and researcher handles — plus a **native HackerOne JSON dossier reader** rendering clean metadata tables, disclosure summaries, full PoC reports, attachments, and public discussion.
- **Native Fetchers for Hacker & Developer Platforms:** Clean zero-boilerplate Markdown & syntax-highlighted code rendering for **GitHub** (repo roots, `/tree/` folders with clickable file browsers, `/blob/` Markdown & exploit code files, Wikis, Issues/PRs, Gists — zero API rate limit), **GitLab**, **HackMD / HedgeDoc**, **GitBook** (`.md` endpoints), **CTFtime** (auto-following original writeups), **Dev.to**, **Pastebin / Rentry**, **Reddit** (threads + top comments), **X / Twitter** (via FixTweet), and **Readability-scored HTML extraction** for security blogs (**The DFIR Report**, **SpecterOps**, **0xdf**, **PortSwigger**, **Substack**, **Hugo/Ghost/WordPress**, etc.).
- **Real-Time Live Web Search + Auto-Indexing:** Every normal search automatically displays offline guides alongside a dedicated **`Web Live`** pane featuring **`[h1]`**, **`[Tavily]`**, **`[0xdf]`**, **`[GitHub]`**, **`[CTFtime]`**, **`[HackMD]`**, **`[GitBook]`**, **`[HackTricks]`**, **`[Exploit]`**, **`[DFIR]`**, **`[Blog]`**, **`[Medium]`**, **`[Dev.to]`**, **`[Substack]`**, **`[Reddit]`**, **`[X]`**, **`[Wiki]`**, and **`[DDG]`**, fused with RRF and cached in an LRU cache. Opening any live hit fetches clean Markdown + images and auto-indexes it offline.
- **Full Reader Navigation & ADHD-Friendly TUI:**
  - **Clickable Reader Controls Toolbar:** `◀ Back` (`Backspace` / `[` / `Alt+←`), `▶ Fwd` (`]` / `Alt+→`), `⬆ Up` (`u`, parent directory/repo), `Tree` (`d`, interactive local Directory Browser & GitHub folder navigator), `TOC` (`t`), `Links` (`o`), `Find` (`Ctrl+F`), and `Zen` (`f`), plus live path breadcrumbs.
  - **In-App Link Browsing:** Click links to GitHub folders/files, HackMD notes, GitBook pages, HackerOne reports, CTFtime writeups, or security blogs right inside `chtsht` — and step back/forward anytime with `Backspace` / `[` and `]`.
  - **Google-style centered Home search screen** with silent background sync (6h cooldown + `--offline` mode), **Zen Focus Mode (`f`)**, and **4 eye-friendly themes (`T`)**: Tokyo Night, Catppuccin Mocha, Gruvbox Dark, Nord.
  - **Full mouse & right-click context menu**: click any code block to copy with variable substitution, click **TOC anchors (`↓`)**, click **relative doc links (`→`)**, right-click anywhere for Copy / Paste / Open in Browser / Fetch in App / Bookmark.
  - **Full CommonMark + GFM + Inline Images**: syntax-highlighted code blocks (`syntect`), column-aligned Unicode tables, ordered & nested lists, strikethrough, task lists, GitHub/Obsidian callouts (`> [!NOTE]`, `> [!WARNING]`, …), plus **inline terminal image rendering** (`ratatui-image` auto-detecting Kitty, Ghostty, WezTerm, iTerm2, Sixel, or Halfblocks) with an **Image Lightbox (`i`)** and offline disk cache.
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

# Crawl configured RSS/sitemap sources (0xdf, CTFtime, PortSwigger, DFIR Report, SpecterOps, Project Zero)
chtsht crawl --source 0xdf-cheatsheets

# Search offline guides or live web / HackerOne reports directly from the CLI
chtsht search "sqli"
chtsht search "cat:ctf-writeups year:2024 type:pwn heap"
chtsht search --web "h1 ssrf critical"
chtsht search --web "h1 idor poc"
chtsht search --web "writeup Cyber Apocalypse"
chtsht fetch "https://hackerone.com/reports/867513"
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
| `Backspace` / `[` / `Alt+←` | Reader: go **Back** to previous document/folder (or click `◀ Back`) |
| `]` / `Alt+→` | Reader: go **Forward** in history (or click `▶ Fwd`) |
| `u` | Reader: go **Up** to parent folder / repo root (or click `⬆ Up`) |
| `d` | Reader: open **Directory Tree** browser (or click `Tree`) |
| `f` | Toggle Zen Focus reader (or click `Zen` / `Split`) |
| `Ctrl+F`, `n` / `N` | Search inside active document (next / previous match) |
| `t` | Open Document Outline / TOC (jump to heading) |
| `o` | Open Links & References modal (`Enter` opens in-app, `o` browser, `c` copy) |
| `y` / **Click code block** | Copy command with `vars.toml` & `{{arg\|default}}` filled |
| `i` / **Click image** | Open full-resolution Image Lightbox (`I` toggles inline images) |
| `b` / `B` | Toggle bookmark / Open Bookmarks |
| `v` | Edit runtime variables (`HOST`, `LHOST`, `USER`, `DOMAIN`, …) |
| `Ctrl+G` | Dedicated live web search (`h1`, `writeup`, `0xdf`, `reddit`, `x`, `wiki`, `tavily`) |
| `T` | Cycle CLI theme (Tokyo Night / Catppuccin / Gruvbox / Nord) |
| `S` / `C` / `w` | Sync repos / Crawl feeds / Fetch URL |
| **Right-click** | Open floating context menu (Copy, Paste, Open in Browser, Fetch in App, Bookmark) |
| `?` | Show built-in shortcuts & search operators |

## Search Operators

- `cat:<category>` — filter by category (`techniques`, `hacktricks`, `web`, `ad`, `privesc`, `commands`, `ctf-writeups`, `forensics`, `osint`, `pwn`, `crypto`, `learning`, `docs`, `cli`, `cloud`, `mobile`, `redteam`)
- `repo:<name>` — filter by source repo (`hacktricks`, `arsenal-ng`, `mitre-attack`, `ctfsearch`, `exploit-notes`, `htb-cyber-apocalypse-2025`, `goad-ad-labs`, …)
- `year:<YYYY>` & `type:<type>` — `ctfsearch.com`-style filtering (e.g. `year:2024 type:pwn heap`)
- **Live search prefixes:**
  - `h1 <q>` / `hackerone <q>` — search 15,300+ disclosed HackerOne reports (supports `critical`, `high`, `medium`, `low`, `poc`, `bounty`, `top`, program names, CVEs, `@researcher`)
  - `writeup <q>` / `ctftime <q>` — focused CTF & security writeup search across CTFtime, 0xdf, GitHub, HackMD, GitBook, Medium, Dev.to, Substack, PortSwigger, DFIR Report, SpecterOps, Trail of Bits & Synacktiv
  - `tavily <q>` / `reddit <q>` / `r/<sub> <q>` / `x <q>` / `wiki <q>` / `0xdf <q>` — scope live search to a single engine
- Automatic abbreviation expansion: `sqli`, `privesc`, `xss`, `lfi`, `rfi`, `rce`, `ssrf`, `ssti`, `xxe`, `csrf`, `idor`, `bola`, `ato`, `revshell`, `adcs`, `bof`, `rop`, `jwt`, `cmdi`, `deser`

## Customizing Sources & Live Search APIs

Edit `~/.config/chtsht/repos.toml` to add any Git repo (`[[repos]]`) or local Markdown/Obsidian notes directory (`[[local]]`), and `~/.config/chtsht/vars.toml` for runtime command placeholders.

To enable **Tavily** full-web live search & JS-page extraction, either export `TAVILY_API_KEY` or save it to `~/.config/chtsht/secrets.toml` (`chmod 600`):

```toml
tavily_api_key = "tvly-..."
```

## Credits & Acknowledgments

`chtsht` stands on the shoulders of the open-source cybersecurity, bug bounty, CTF, and Rust communities. Huge credit and gratitude to every author, researcher, maintainer, dataset curator, website, and library below:

### Live Bug Bounty, Search & Content Platforms

- **[FortiSec — Top Disclosed HackerOne Reports](https://reports.fortisec.co.uk/)** — Curated dataset of 15,300+ publicly disclosed HackerOne reports with severity, CVE, PoC, and bounty enrichment (`[h1]`).
- **[HackerOne](https://hackerone.com/hacktivity)** — Publicly disclosed vulnerability reports and JSON endpoints powering the native `[h1]` dossier reader.
- **[0xdf Hacks Stuff](https://0xdf.gitlab.io/)** — HackTheBox walkthroughs, CTF writeups, and pentest cheatsheets.
- **[CTFtime](https://ctftime.org/)** — Community CTF writeups, tasks, and RSS feed.
- **[Tavily](https://tavily.com/)** — Real-time web search and content extraction API.
- **[GitHub](https://github.com/) & [GitHub Gist](https://gist.github.com/)** — Repository search, file trees, wikis, issues, and raw writeup/code hosting.
- **[GitLab](https://gitlab.com/)** — Repository and raw file hosting.
- **[HackMD](https://hackmd.io/) & [HedgeDoc](https://hedgedoc.org/)** — Collaborative Markdown notes and CTF team writeups.
- **[GitBook](https://www.gitbook.com/)** — Security documentation spaces and native Markdown endpoints.
- **[DEV Community (Dev.to)](https://dev.to/)** — Public article API and community security writeups.
- **[Medium](https://medium.com/) & [InfoSec Write-ups](https://infosecwriteups.com/)** — Community bug bounty and CTF writeups.
- **[Substack](https://substack.com/)** — Independent security research newsletters.
- **[Reddit](https://www.reddit.com/)** — Security communities (`r/netsec`, `r/bugbounty`, `r/hackthebox`, etc.) and public JSON threads.
- **[X / Twitter](https://x.com/) & [FixTweet (FxTwitter)](https://github.com/FixTweet/FxTwitter)** — Security researcher threads and public status JSON API.
- **[Wikipedia](https://en.wikipedia.org/)** — MediaWiki public search API for technical protocol & concept references.
- **[DuckDuckGo](https://duckduckgo.com/) & [Google News RSS](https://news.google.com/)** — Privacy-friendly web search fallbacks.
- **[Pastebin](https://pastebin.com/) & [Rentry](https://rentry.co/)** — Raw text and Markdown paste hosting.

### Built-In Offline Knowledge Repositories

#### Techniques, Methodologies & Handbooks
- **[MITRE ATT&CK (CTI)](https://github.com/mitre/cti)** by MITRE
- **[HackTricks](https://github.com/HackTricks-wiki/hacktricks)** & **[HackTricks Cloud](https://github.com/HackTricks-wiki/hacktricks-cloud)** by Carlos Polop & contributors
- **[Trail of Bits Testing Handbook](https://github.com/trailofbits/testing-handbook)** by Trail of Bits
- **[ir0nstone Cybersec Notes](https://github.com/ir0nstone/cybersec-notes)** by ir0nstone
- **[Exploit-Notes](https://github.com/hdks-bug/exploitnotes)** by Hideki / hdks-bug

#### Pentest, Payloads, Active Directory & Red Team
- **[arsenal-ng](https://github.com/halilkirazkaya/arsenal-ng)** by Halil Kirazkaya (inspired by Orange-Cyberdefense's `arsenal`)
- **[PayloadsAllTheThings](https://github.com/swisskyrepo/PayloadsAllTheThings)**, **[InternalAllTheThings](https://github.com/swisskyrepo/InternalAllTheThings)** & **[HardwareAllTheThings](https://github.com/swisskyrepo/HardwareAllTheThings)** by Swissky & contributors
- **[The Hacker Recipes](https://github.com/The-Hacker-Recipes/The-Hacker-Recipes)** by Charlie Bromberg (Shutdown) & contributors
- **[Pentest Book](https://github.com/six2dez/pentest-book)** by six2dez
- **[OSCP Cheatsheet](https://github.com/0xsyr0/OSCP)** by 0xsyr0
- **[RedTeaming Tactics and Techniques (ired.team)](https://github.com/mantvydasb/RedTeaming-Tactics-and-Techniques)** by Mantvydas Baranauskas (spotheplanet)
- **[Active Directory Exploitation Cheat Sheet](https://github.com/S1ckB0y1337/Active-Directory-Exploitation-Cheat-Sheet)** by S1ckB0y1337
- **[WADComs](https://github.com/WADComs/WADComs.github.io)** by WADComs contributors
- **[Atomic Red Team](https://github.com/redcanaryco/atomic-red-team)** by Red Canary
- **[GOAD (Game of Active Directory)](https://github.com/Orange-Cyberdefense/GOAD)** by Orange Cyberdefense / Mayfly
- **[xapax Security Notes](https://github.com/xapax/security)** by xapax
- **[Ignite Technologies Mindmaps](https://github.com/Ignitetechnologies/Mindmap)** & **[Privilege Escalation](https://github.com/Ignitetechnologies/Privilege-Escalation)** by Ignite Technologies

#### Living off the Land & Privilege Escalation
- **[GTFOBins](https://github.com/GTFOBins/GTFOBins.github.io)** by GTFOBins contributors
- **[LOLBAS](https://github.com/LOLBAS-Project/LOLBAS)** by the LOLBAS Project
- **[LOOBins](https://github.com/infosecB/LOOBins)** by infosecB & contributors
- **[LOLDrivers](https://github.com/magicsword-io/LOLDrivers)** by MagicSword
- **[HijackLibs](https://github.com/wietze/HijackLibs)** by Wietze Beukema

#### CTF, Binary Exploitation, Cryptography & Learning Platforms
- **[ctfsearch-data](https://github.com/KevinL10/ctfsearch-data)** by KevinL10
- **[HackTheBox Official CTF Writeups](https://github.com/hackthebox)** — [Cyber Apocalypse 2024](https://github.com/hackthebox/cyber-apocalypse-2024), [Cyber Apocalypse 2025](https://github.com/hackthebox/cyber-apocalypse-2025), [Uni CTF 2023](https://github.com/hackthebox/uni-ctf-2023), [Business CTF 2024](https://github.com/hackthebox/business-ctf-2024)
- **[CryptoHack CryptoBook](https://github.com/cryptohack/CryptoBook)** by CryptoHack
- **[pwn.college Dojos](https://github.com/pwncollege)** — [Intro to Cybersecurity](https://github.com/pwncollege/intro-to-cybersecurity-dojo), [Software Exploitation](https://github.com/pwncollege/software-exploitation-dojo), [System Security](https://github.com/pwncollege/system-security-dojo), [Linux Luminarium](https://github.com/pwncollege/linux-luminarium)
- **[CTF-Wiki](https://github.com/ctf-wiki/ctf-wiki)** by CTF-Wiki contributors
- **[Nightmare](https://github.com/guyinatuxedo/nightmare)** by guyinatuxedo
- **[how2heap](https://github.com/shellphish/how2heap)** by Shellphish
- **[Crypton](https://github.com/ashutosh1206/Crypton)** by Ashutosh Ahelleya
- **[Dvd848 CTFs](https://github.com/Dvd848/CTFs)** by Dvd848
- **[Awesome CTF](https://github.com/apsdehal/awesome-ctf)** by apsdehal

#### Forensics, DFIR, Malware Analysis, OSINT & Web Security
- **[Awesome Forensics](https://github.com/cugu/awesome-forensics)** by cugu
- **[Awesome Malware Analysis](https://github.com/rshipp/awesome-malware-analysis)** by rshipp
- **[Awesome Incident Response](https://github.com/meirwah/awesome-incident-response)** by meirwah
- **[Awesome OSINT](https://github.com/jivoi/awesome-osint)** by jivoi
- **[Awesome Web Security](https://github.com/qazbnm456/awesome-web-security)** by qazbnm456
- **[OWASP CheatSheetSeries](https://github.com/OWASP/CheatSheetSeries)**, **[OWASP WSTG](https://github.com/OWASP/wstg)**, **[OWASP API Security](https://github.com/OWASP/API-Security)** & **[OWASP MASTG](https://github.com/OWASP/owasp-mastg)** by OWASP

#### Developer, Shell & CLI Documentation
- **[Devhints](https://github.com/rstacruz/cheatsheets)** by Rico Sta. Cruz
- **[Pure Bash Bible](https://github.com/dylanaraps/pure-bash-bible)** by Dylan Araps
- **[tldr-pages](https://github.com/tldr-pages/tldr)** by the tldr-pages community
- **[cheat/cheatsheets](https://github.com/cheat/cheatsheets)** by Chris Lane & contributors
- **[The Book of Secret Knowledge](https://github.com/trimstray/the-book-of-secret-knowledge)** by trimstray

### Built-In Security Research Feeds & Sitemaps

- **[PortSwigger Web Security Academy & Research](https://portswigger.net/research)**
- **[ProjectDiscovery Blog](https://blog.projectdiscovery.io/)**
- **[Trail of Bits Blog](https://blog.trailofbits.com/)**
- **[Synacktiv Publications](https://www.synacktiv.com/en/publications)**
- **[The DFIR Report](https://thedfirreport.com/)**
- **[SpecterOps Blog](https://posts.specterops.io/)**
- **[Google Project Zero](https://googleprojectzero.blogspot.com/)**
- **[The Rust Programming Language Blog](https://blog.rust-lang.org/)**

### Core Rust Libraries & Tools Used to Build `chtsht`

- **TUI & Terminal Graphics:** [ratatui](https://github.com/ratatui/ratatui), [ratatui-image](https://github.com/benjajaja/ratatui-image), [crossterm](https://github.com/crossterm-rs/crossterm), [image](https://github.com/image-rs/image)
- **Markdown & Syntax Highlighting:** [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark), [syntect](https://github.com/trishume/syntect), [htmd](https://github.com/letmutex/htmd)
- **Embedded Search & Storage:** [rusqlite](https://github.com/rusqlite/rusqlite) (with bundled [SQLite FTS5](https://www.sqlite.org/fts5.html))
- **Async Runtime & Parallelism:** [tokio](https://github.com/tokio-rs/tokio), [rayon](https://github.com/rayon-rs/rayon), [futures](https://github.com/rust-lang/futures-rs)
- **Networking, HTML & Feed Parsing:** [reqwest](https://github.com/seanmonstar/reqwest) (with `rustls`), [scraper](https://github.com/rust-scraper/scraper), [feed-rs](https://github.com/feed-rs/feed-rs), [quick-xml](https://github.com/tafia/quick-xml), [url](https://github.com/servo/rust-url)
- **CLI, Serialization & Utilities:** [clap](https://github.com/clap-rs/clap), [serde](https://github.com/serde-rs/serde), `serde_json`, `serde_yaml`, [toml](https://github.com/toml-rs/toml), [csv](https://github.com/BurntSushi/rust-csv), [ignore](https://github.com/BurntSushi/ripgrep/tree/master/crates/ignore), [arboard](https://github.com/1Password/arboard), `sha2`, `hex`, `base64`, `flate2`, `tar`, `semver`, `dirs`, `thiserror`, `anyhow`, `tracing`, and [Git](https://git-scm.com/)
- **Color Palette Inspiration:** [Tokyo Night](https://github.com/enkia/tokyo-night-vscode-theme), [Catppuccin Mocha](https://github.com/catppuccin/catppuccin), [Gruvbox](https://github.com/morhetz/gruvbox), and [Nord](https://www.nordtheme.com/)

## License

Apache-2.0 — see [LICENSE](LICENSE).
