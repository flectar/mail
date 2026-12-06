#!/usr/bin/env python3
"""Write the GitHub Pages index pages of the RPM repository.

    rpm-repo-pages.py SITE_DIR FINGERPRINT

SITE_DIR holds the signed repository in rpm/. GitHub Pages lists no
directories and needs an index.html at the top of the site, so this writes
SITE_DIR/index.html and SITE_DIR/rpm/index.html. The second lists the
repository's files, the commands that add it and the fingerprint of the key
that signs it.
"""

import html
import sys
from pathlib import Path
from urllib.parse import quote

INSTALL_GUIDE = "https://github.com/flectar/mail/blob/main/docs/install.md#rpm"
PROJECT = "https://github.com/flectar/mail"

STYLE = """\
:root { color-scheme: light dark; --text: #1f2328; --muted: #59636e; --line: #d1d9e0; --code: #f6f8fa; --link: #0969da; }
@media (prefers-color-scheme: dark) {
  :root { --text: #f0f6fc; --muted: #9198a1; --line: #3d444d; --code: #151b23; --link: #4493f8; }
}
body { margin: 0 auto; max-width: 46rem; padding: 2rem 1rem; background: Canvas; color: var(--text);
  font: 16px/1.5 system-ui, -apple-system, "Segoe UI", sans-serif; }
h1 { font-size: 1.6rem; margin: 0 0 1rem; }
h2 { font-size: 1.1rem; margin: 2rem 0 0.5rem; }
a { color: var(--link); }
p, li { color: var(--text); }
pre, code { font: 0.9rem/1.5 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }
pre { background: var(--code); border: 1px solid var(--line); border-radius: 6px; padding: 0.75rem 1rem; overflow-x: auto; }
table { border-collapse: collapse; width: 100%; }
th, td { border-bottom: 1px solid var(--line); padding: 0.4rem 0.5rem; text-align: left; }
th { color: var(--muted); font-weight: 600; }
td.size { text-align: right; white-space: nowrap; color: var(--muted); }
td.name { word-break: break-all; }
"""


def page(title: str, body: str) -> str:
    return (
        "<!doctype html>\n"
        '<html lang="en">\n'
        "<head>\n"
        '<meta charset="utf-8">\n'
        '<meta name="viewport" content="width=device-width, initial-scale=1">\n'
        f"<title>{html.escape(title)}</title>\n"
        f"<style>\n{STYLE}</style>\n"
        "</head>\n"
        f"<body>\n{body}</body>\n"
        "</html>\n"
    )


def size(count: int) -> str:
    if count < 1024:
        return f"{count} B"
    if count < 1024 * 1024:
        return f"{count / 1024:.1f} KiB"
    return f"{count / (1024 * 1024):.1f} MiB"


def spaced(fingerprint: str) -> str:
    """The fingerprint in the groups gpg and docs/install.md print it in."""
    groups = [fingerprint[i : i + 4] for i in range(0, len(fingerprint), 4)]
    return " ".join(groups[:5]) + "  " + " ".join(groups[5:])


def base_url(repo_file: Path) -> str:
    for line in repo_file.read_text(encoding="utf-8").splitlines():
        key, _, value = line.partition("=")
        if key.strip() == "baseurl":
            url = value.strip().rstrip("/")
            if not url.startswith("https://"):
                raise SystemExit(f"{repo_file}: baseurl {url!r} isn't https")
            return url
    raise SystemExit(f"{repo_file} has no baseurl")


def repository_page(repo: Path, fingerprint: str) -> str:
    repo_file = f"{base_url(repo / 'flectar-mail.repo')}/flectar-mail.repo"
    files = sorted(p for p in repo.rglob("*") if p.is_file() and p.name != "index.html")
    if not any(p.suffix == ".rpm" for p in files):
        raise SystemExit(f"{repo} holds no RPMs")
    rows = []
    for path in files:
        name = path.relative_to(repo).as_posix()
        rows.append(
            f'<tr><td class="name"><a href="{html.escape(quote(name))}">{html.escape(name)}</a></td>'
            f'<td class="size">{size(path.stat().st_size)}</td></tr>\n'
        )
    url = html.escape(repo_file)
    body = (
        "<h1>Flectar Mail RPM repository</h1>\n"
        "<p>Signed packages of Flectar Mail for Fedora, openSUSE and Red Hat Enterprise Linux, "
        "on x86_64 and aarch64. "
        f'The <a href="{INSTALL_GUIDE}">install guide</a> lists the supported releases.</p>\n'
        "<h2>Fedora and Enterprise Linux</h2>\n"
        f"<pre><code>sudo curl -fsSLo /etc/yum.repos.d/flectar-mail.repo {url}\n"
        "sudo dnf install flectar-mail</code></pre>\n"
        "<h2>openSUSE</h2>\n"
        f"<pre><code>sudo zypper addrepo {url}\nsudo zypper install flectar-mail</code></pre>\n"
        "<p>The first install asks you to trust the repository's signing key, "
        '"Flectar Mail packages". Check that its fingerprint is '
        f"<code>{html.escape(spaced(fingerprint))}</code> before you accept it.</p>\n"
        "<h2>Files</h2>\n"
        '<table>\n<thead><tr><th scope="col">Name</th><th scope="col">Size</th></tr></thead>\n'
        f"<tbody>\n{''.join(rows)}</tbody>\n</table>\n"
    )
    return page("Flectar Mail RPM repository", body)


def site_page() -> str:
    body = (
        "<h1>Flectar Mail</h1>\n"
        '<p>This site hosts Flectar Mail\'s <a href="rpm/">RPM repository</a>. '
        f'Other downloads and the source code are on <a href="{PROJECT}">GitHub</a>.</p>\n'
    )
    return page("Flectar Mail", body)


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    site, fingerprint = Path(sys.argv[1]), sys.argv[2].replace(" ", "").upper()
    if len(fingerprint) != 40 or any(c not in "0123456789ABCDEF" for c in fingerprint):
        raise SystemExit(f"not a fingerprint: {sys.argv[2]!r}")
    repo = site / "rpm"
    (repo / "index.html").write_text(repository_page(repo, fingerprint), encoding="utf-8")
    (site / "index.html").write_text(site_page(), encoding="utf-8")


if __name__ == "__main__":
    main()
