The giant.build website and docs, built with [Zola](https://www.getzola.org) (0.23).

```bash
giant //site:serve    # http://127.0.0.1:1111, rebuilds on changes
giant //site:build    # into public/
```

Pages live in `content/`, as plain Markdown (templating is off, so `{{name}}` in examples is
safe). `templates/` has the layouts and `static/` the CSS, JS and self-hosted fonts (Archivo
and IBM Plex Mono, both OFL). `giant-theme.json` is the code highlighting theme: grey comments,
ink for everything else.

Pushing to `main` deploys it to GitHub Pages through `.github/workflows/site.yml`. The custom
domain is set in the repository's Pages settings.
