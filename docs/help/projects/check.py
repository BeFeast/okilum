#!/usr/bin/env python3
"""Projects Help: asset closure, matching instructions and site install."""
from html.parser import HTMLParser
import importlib.util
from pathlib import Path
import re
import tempfile
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parent


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.references = []
        self.ids = set()
        self.guide = []
        self.in_guide = False

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if "id" in attrs:
            self.ids.add(attrs["id"])
        if tag == "article":
            self.in_guide = attrs.get("id") == "steps"
        if self.in_guide and tag in ("p", "li", "h2", "h3"):
            self.guide.append(" ")
        for key in ("href", "src", "poster"):
            if key in attrs:
                self.references.append((tag, key, attrs[key]))

    def handle_endtag(self, tag):
        if tag == "article":
            self.in_guide = False

    def handle_data(self, data):
        if self.in_guide:
            self.guide.append(data)


def reference(tag, key, ref, ids):
    url = urlsplit(ref)
    if url.scheme == "data" and tag == "link":
        return
    if url.scheme or url.netloc:
        assert tag == "a" and key == "href" and url.scheme == "https" and url.netloc == "okilum.app", ref
        return
    assert not url.query, ref
    if url.path:
        target = (ROOT / unquote(url.path)).resolve()
        assert target.is_relative_to(ROOT) and target.is_file(), ref
    elif url.fragment:
        assert unquote(url.fragment) in ids, ref


def normalize(text):
    return " ".join(text.split())


def installer():
    spec = importlib.util.spec_from_file_location("projects_site", ROOT / "install-site.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    html = (ROOT / "index.html").read_text()
    page = Page()
    page.feed(html)
    for args in page.references:
        reference(*args, page.ids)
    for ref in ("../index.html", "assets/missing.ttf", "assets/Manrope.ttf?v=1", "https://example.test/font.ttf", "//example.test/font.ttf"):
        try:
            reference("source", "src", ref, page.ids)
        except AssertionError:
            pass
        else:
            raise AssertionError(f"Invalid resource accepted: {ref}")
    for ref in re.findall(r"url\([\"']?([^)'\"]+)", html):
        reference("style", "src", ref, page.ids)
    assert not re.search(r"\b(fetch|XMLHttpRequest|WebSocket)\s*\(", html)
    written = (ROOT / "setup.md").read_text().split("\n", 1)[1]
    written = re.sub(r"^\s*(?:#+ |\d+\. )", "", written, flags=re.M).replace("**", "").replace("`", "")
    assert normalize(written) in normalize("".join(page.guide)), "Website and in-app instructions diverged"
    source = (ROOT.parents[2] / "crates/okilum-shell-kit/src/reader_projects_help.rs").read_text()
    assert 'include_str!("../../../docs/help/projects/setup.md")' in source
    site = installer()
    with tempfile.TemporaryDirectory() as directory:
        site_root = Path(directory)
        (site_root / "src").mkdir()
        build = "SRC = ROOT / 'src'\nOUT = ROOT / 'public'\n"
        (site_root / "build.py").write_text(build)
        footer = '<nav class="footer-links" aria-label="Footer navigation"></nav>'
        for name in ("home.html", "shell.html"):
            (site_root / "src" / name).write_text(footer)
        site.install(site_root)
        site.install(site_root)
        assert (site_root / "build.py").read_text() == build + site.HOOK
        for name in ("home.html", "shell.html"):
            assert (site_root / "src" / name).read_text().count(site.LINK) == 1
        for name in site.FILES:
            assert (site_root / "src/help/projects" / name).read_bytes() == (ROOT / name).read_bytes()
    with tempfile.TemporaryDirectory() as directory:
        site_root = Path(directory)
        (site_root / "build.py").write_text("print('other layout')\n")
        try:
            site.install(site_root)
        except ValueError:
            pass
        else:
            raise AssertionError("Unsupported site layout accepted")
        assert not (site_root / "src").exists()
    print("Projects Help: asset closure, matching instructions and site integration PASS")


if __name__ == "__main__":
    main()
