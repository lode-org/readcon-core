from pathlib import Path

import meerkat

project = "readcon-core"
copyright = "2025--present, LODE developers"
author = "LODE developers"
_version_path = Path(__file__).resolve().parents[2] / "VERSION"
_version_text = _version_path.read_text(encoding="utf-8")
if _version_text.count("\n") != 1 or not _version_text.endswith("\n"):
    raise SystemExit(f"{_version_path} must be one line ending in a single newline")
release = _version_text[:-1]

extensions = [
    "sphinx.ext.autodoc",
    "sphinx.ext.intersphinx",
    "sphinx.ext.graphviz",
    "sphinxcontrib.bibtex",
    "sphinx_copybutton",
    "sphinx_design",
    "sphinxcontrib.mermaid",
    "sphinx_sitemap",
    "meerkat.sphinx_discoverability",
]

bibtex_bibfiles = ["references.bib"]
bibtex_default_style = "alpha"
bibtex_reference_style = "author_year"

templates_path = ["_templates"]
exclude_patterns = [
    # Pre-generated rust:* directive pages need sphinxcontrib-rust, which CI
    # does not install; the Rust API link points at docs.rs instead.
    "crates/**",
]

# Mermaid nodes on their own light plate (matches the static SVG figures);
# WCAG AA in both page themes instead of theme-recolored boxes with dark text.
mermaid_init_js = """
mermaid.initialize({
  startOnLoad: true,
  theme: "base",
  themeVariables: {
    fontFamily: "Atkinson Hyperlegible, system-ui, sans-serif",
    fontSize: "14px",
    primaryColor: "#EEF2FF",
    primaryTextColor: "#1E1B4B",
    primaryBorderColor: "#6366F1",
    secondaryColor: "#E0E7FF",
    secondaryTextColor: "#1E1B4B",
    tertiaryColor: "#F8FAFC",
    tertiaryTextColor: "#1E1B4B",
    lineColor: "#64748B",
    textColor: "#1E1B4B",
    clusterBkg: "#F8FAFC",
    clusterBorder: "#94A3B8",
    edgeLabelBackground: "#F8FAFC",
    titleColor: "#1E1B4B"
  }
});
"""

_MEERKAT_STATIC = str(
    Path(meerkat.__file__).resolve().parent / "sphinx_site" / "static"
)

# Pre-generated crate RST under docs/source/crates/ (no sphinxcontrib-rust in CI)
html_theme = "shibuya"
html_static_path = ["_static", _MEERKAT_STATIC]
# Serve the metadata JSON Schema at its $id URL (…/schema/con-metadata.schema.json)
html_extra_path = ["_extra", "../../llms.txt", "llms-full.txt"]
html_favicon = "_static/favicon.svg"
html_title = "readcon-core documentation"
html_baseurl = "https://lode-org.github.io/readcon-core/"
sitemap_url_scheme = "{link}"

meerkat_antics_token = "9680f71a548d4bb7a2455e1c73ca8849"
meerkat_snapper_enable = True
meerkat_snapper_engine = "wasm"

# Edit-this-page + repo-stats sidebars (Shibuya / rgpot / rgpycrumbs parity)
html_context = {
    "source_type": "github",
    "source_user": "lode-org",
    "source_repo": "readcon-core",
    "source_version": "main",
    "source_docs_path": "/docs/source/",
}

html_sidebars = {
    "**": [
        "sidebars/localtoc.html",
        "sidebars/repo-stats.html",
        "sidebars/edit-this-page.html",
    ],
}

html_theme_options = {
    "github_url": "https://github.com/lode-org/readcon-core",
    "accent_color": "indigo",
    "dark_code": True,
    "globaltoc_expand_depth": 1,
    # Compact mark + wordmark for the nav (hero uses HTML brand row + mark.svg).
    "light_logo": "_static/logo-nav-light.svg",
    "dark_logo": "_static/logo-nav-dark.svg",
    "nav_links": [
        {"title": "Start", "url": "getting-started"},
        {
            "title": "Learn",
            "children": [
                {
                    "title": "Tutorial — first CON checkpoint",
                    "url": "tutorial",
                    "summary": "One Good Tutorial: read, inspect, write, build",
                },
                {
                    "title": "How-to — migrate onto CON",
                    "url": "migrate",
                    "summary": "API, convert CLI, readcon-db, plotting path",
                },
                {
                    "title": "How-to — CON I/O by language",
                    "url": "howto",
                    "summary": "Task recipes for every binding",
                },
                {
                    "title": "Tutorial — XYZ/PDB/GRO → CON",
                    "url": "chemfiles-tutorial",
                    "summary": "Convert foreign formats into CON",
                },
            ],
        },
        {
            "title": "Convert",
            "children": [
                {
                    "title": "Tutorial — XYZ/PDB/GRO → CON",
                    "url": "chemfiles-tutorial",
                    "summary": "End-to-end format conversion",
                },
                {
                    "title": "Executable conversion notebook",
                    "url": "chemfiles-notebook",
                    "summary": "Org Babel: scripts/run-chemfiles-notebook.sh",
                },
                {
                    "title": "How-to recipes",
                    "url": "chemfiles-howto",
                    "summary": "Batch convert, C API, install choices",
                },
                {
                    "title": "Explain — why conversion is optional",
                    "url": "chemfiles-explain",
                    "summary": "Bonds, indices, two install flavours",
                },
                {
                    "title": "Reference",
                    "url": "chemfiles-reference",
                    "summary": "APIs, grammar, install matrix",
                },
            ],
        },
        {
            "title": "Ecosystem",
            "children": [
                {
                    "title": "eOn",
                    "url": "https://eondocs.org",
                    "summary": "Saddle-point search on PESs",
                },
                {
                    "title": "rgpot",
                    "url": "https://rgpot.rgoswami.me",
                    "summary": "Potential evaluation toolkit",
                },
                {
                    "title": "rgmin",
                    "url": "https://omnipotentrpc.github.io/rgmin",
                    "summary": "Minimizers",
                },
                {
                    "title": "rgsaddle",
                    "url": "https://omnipotentrpc.github.io/rgsaddle",
                    "summary": "Saddle searches",
                },
                {
                    "title": "cpmdc",
                    "url": "https://cpmdc.rgoswami.me",
                    "summary": "CPMD client",
                },
                {
                    "title": "rgpycrumbs",
                    "url": "https://rgpycrumbs.rgoswami.me",
                    "summary": "CLI helpers for LODE / eOn workflows",
                },
                {
                    "title": "minimage",
                    "url": "https://lode-org.github.io/minimage",
                    "summary": "Minimum-image distances",
                },
                {
                    "title": "linkcell",
                    "url": "https://docs.rs/linkcell",
                    "summary": "Cell lists",
                },
                {
                    "title": "readcon-db",
                    "url": "https://lode-org.github.io/readcon-db",
                    "summary": "mmap CON/convel corpus: indexes, xxHash3 match, multi-reader",
                },
                {
                    "title": "readcon-ops",
                    "url": "https://github.com/lode-org/readcon-ops",
                    "summary": "CON operations",
                },
            ],
        },
        {"title": "Spec", "url": "spec"},
        {"title": "Benchmarks", "url": "benchmarks"},
    ],
}

copybutton_prompt_text = r">>> |\.\.\. |\$ |In \[\d*\]: | {2,5}\.\.\.: | {5,8}: "
copybutton_prompt_is_regexp = True
# Do not copy line numbers / prompts; keep blocks paste-friendly
copybutton_exclude = ".linenos, .gp, .go"
copybutton_line_continuation_character = "\\"
copybutton_here_doc_delimiter = "EOF"

intersphinx_mapping = {
    "python": ("https://docs.python.org/3", None),
    "numpy": ("https://numpy.org/doc/stable", None),
    # Hosted objects.inv may be absent in offline CI; explicit URL still documents the peer.
    "readcon-db": ("https://lode-org.github.io/readcon-db/", None),
}


def _manual_preview(app, pagename, templatename, context, doctree):
    """Give generated reference pages and the manual a shared preview."""
    import html
    import re

    from docutils import nodes

    meta = dict(context.get("meta") or {})
    if not meta.get("cover") and not meta.get("image"):
        meta["cover"] = html_baseurl + "_static/preview.png"
    if pagename == "index":
        meta["description"] = "Read and write eOn CON files, check the simulation cell and work with atomic positions and velocities from Python, C or Rust."
    elif not meta.get("description"):
        title = context.get("title") or pagename.rsplit("/", 1)[-1]
        title = html.unescape(re.sub("<[^>]*>", "", title))
        meta["description"] = f"{title} in the {project} manual."
        if doctree is not None:
            for para in doctree.findall(nodes.paragraph):
                text = " ".join(para.astext().split())
                if len(text) >= 45:
                    if len(text) > 160:
                        text = text[:157].rsplit(" ", 1)[0] + "..."
                    meta["description"] = text
                    break
    context["meta"] = meta


def setup(app):
    app.connect("html-page-context", _manual_preview, priority=620)
    app.add_css_file("meerkat-services.css")
    app.add_css_file("custom.css")
