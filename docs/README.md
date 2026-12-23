# Apsides documentation site

This directory is a self-contained [Astro Starlight](https://starlight.astro.build/) site. The
existing files under `reference/` are the detailed implementation and contract
references; the other pages provide a guided path through them.

Requires cuenv 0.56.1 and Bun 1.5.0. Run these tasks from the repository root.

```sh
cuenv task docsDev
```

Build the static site with:

```sh
cuenv task docsBuild
```

`cuenv task docsBuild` checks content schemas, writes the static site to `docs/dist/`,
then validates every internal HTML target and fragment. Broken internal links
fail the build.

`scripts/prepare-content.mjs` creates an ignored Starlight content tree before
each development or production build. It mirrors the canonical contract files
without modifying them and supplies the frontmatter Starlight requires.

The docs use their own `package.json` and frozen `bun.lock` so Astro and its
dependencies stay outside the authoring compiler's release identity.
