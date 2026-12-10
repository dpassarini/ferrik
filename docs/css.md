# Styling (Tailwind CSS & Plain CSS)

Ferrik apps use **[Tailwind CSS v4](https://tailwindcss.com)** by default. Tailwind is compiled ahead
of time by the **standalone CLI** (no Node.js required) into a static, same-origin
`public/styles.css`, so the Zero-JS Content-Security-Policy (`script-src 'none'; style-src 'self'`)
stays intact — no CDN scripts, no inline styles.

## Choosing a CSS strategy

```bash
ferrik new my_app                  # Tailwind CSS (default)
ferrik new my_app --css tailwind   # same as above, explicit
ferrik new my_app --css plain      # minimal classless CSS, no build step
ferrik new my_app --skip-tailwind  # shortcut for --css plain
```

The choice is recorded in `config/app.toml` so CLI commands know how to handle styles:

```toml
# CSS strategy used by generators and `ferrik css build`: "tailwind" or "plain".
css = "tailwind"
```

Applications created before this option existed (no `css` key) are treated as `plain`.

## Tailwind file layout

```text
my_app/
├── assets/
│   └── tailwind/
│       └── application.css   # Tailwind entrypoint (@import "tailwindcss", @theme, base styles)
├── public/
│   └── styles.css            # Compiled output served at /public/styles.css
└── templates/                # Scanned for utility classes (@source "../../templates")
```

`assets/tailwind/application.css` ships with:

- `@import "tailwindcss" source(none)` plus explicit `@source` entries for `templates/` and `src/`
  (the `target/` directory is never scanned).
- A `brand` color palette in `@theme` (`bg-brand-600`, `text-brand-500`, ...).
- An `@layer base` block that styles semantic HTML inside `<main>` (headings, tables, forms,
  buttons, `section[role="alert"]`), while `ferrik generate scaffold` emits Tailwind-styled
  templates (`index`, `show`, `new`, `edit`, `_form`) automatically whenever `css = "tailwind"`.

Until the first build runs, `public/styles.css` contains a readable semantic fallback stylesheet.

## Building

```bash
ferrik css build           # one-off build
ferrik css build --watch   # rebuild when templates or the input stylesheet change
ferrik css build --minify  # production build
ferrik css build --json    # structured output for agents
```

`ferrik serve` automatically starts `tailwindcss --watch` alongside the server for Tailwind apps
(pass `--skip-css` to disable it). If the Tailwind CLI is not installed, `serve` prints a warning
and keeps serving the existing `public/styles.css`. On `plain` apps, `ferrik css build` is a no-op
that reports `"status": "skipped"`.

## Installing the Tailwind CLI

Run `ferrik css install` inside your project to download the matching standalone executable for
your OS/architecture into `.ferrik/bin/tailwindcss` (git-ignored, no Node.js required):

```bash
ferrik css install                  # latest release
ferrik css install --version v4.1.0 # pin a specific release tag
ferrik css install --force          # re-download / upgrade
ferrik css install --json           # machine-readable output
```

Ferrik looks for the executable in this order:

1. `$FERRIK_TAILWIND_BIN` (absolute path, or relative to the project root)
2. `.ferrik/bin/tailwindcss` (installed by `ferrik css install`, git-ignored)
3. `node_modules/.bin/tailwindcss` (if you prefer `npm install -D tailwindcss @tailwindcss/cli`)
4. `tailwindcss` on your `PATH`

You can also download the standalone executable manually from
<https://github.com/tailwindlabs/tailwindcss/releases/latest>.

## Production

Run `ferrik css build --minify` during your build/deploy step (before packaging `public/`).
