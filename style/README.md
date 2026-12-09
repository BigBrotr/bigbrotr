# Viewfinder: the BigBrotr style

A surveillance monitor that keeps a careful log.

- Warm paper to read on, night to watch on.
- The logo violet for covers and as the only accent.
- An amber recording light for what is live now.
- Every number and timestamp in monospace.
- Viewfinder corners around the one thing that matters on a screen.

The rules and values are in [`system/README.md`](../system/README.md) and [`system/tokens.css`](../system/tokens.css). This page shows the 7 HTML pages as images. To browse them, clone the repository and open `style/index.html`.

![The cover, light theme](../screens/style-index-cover-light.webp)

[The same cover in the dark theme](../screens/style-index-cover-dark.webp)

**Contents** · [Overview](#overview) · [Foundations](#foundations) · [Components](#components) · [Data and charts](#data-and-charts) · [Terminal](#terminal) · [Web interface](#web-interface) · [Docs and sharing](#docs-and-sharing)

---

## Overview

The logo is an ostrich with a camera on its head: the product watches the network. The style takes three things from surveillance and makes them useful. It does not turn into a costume.

Page: [`style/index.html`](index.html)

### The idea

![The idea](../screens/style-index-idea.webp)

### Everything at a glance

![Everything at a glance](../screens/style-index-everything-at-a-glance.webp)

### The pages of the system

![The pages of the system](../screens/style-index-pages.webp)

### Style choices

![Style choices](../screens/style-index-style-choices.webp)

## Foundations

The logo and how to use it. The name. Color, with each contrast measured. Typefaces, spacing, the viewfinder. Everything else is built from here.

Page: [`style/foundations.html`](foundations.html)

### The logo

![The logo](../screens/style-foundations-logo.webp)

### The name and the lockups

![The name and the lockups](../screens/style-foundations-name.webp)

### Color

![Color](../screens/style-foundations-color.webp)

### Typefaces

![Typefaces](../screens/style-foundations-typefaces.webp)

### Spacing, shapes, motion

![Spacing, shapes, motion](../screens/style-foundations-spacing-shapes-motion.webp)

### The viewfinder and the log

![The viewfinder and the log](../screens/style-foundations-viewfinder.webp)

## Components

The pieces that make up the web interface, the documentation and the product preview. All of them read the tokens: they change theme by themselves and contain no hand-written colors.

Page: [`style/components.html`](components.html)

### Actions and fields

![Actions and fields](../screens/style-components-actions-and-fields.webp)

### State, labels, identifiers

![State, labels, identifiers](../screens/style-components-state-labels-identifiers.webp)

### Numbers and tables

![Numbers and tables](../screens/style-components-numbers-and-tables.webp)

### Cards, alerts, code

![Cards, alerts, code](../screens/style-components-cards-alerts-code.webp)

### The choice

![The choice](../screens/style-components-choice.webp)

### Empty states and waits

![Empty states and waits](../screens/style-components-empty-states-and-waits.webp)

## Data and charts

BigBrotr shows four main things: how many relays there are and of which type, how they do over time, how large the archive is, and who served an event and when. Each chart below shows one of these cases, with the token colors.

Page: [`style/data.html`](data.html)

### Rules

![Rules](../screens/style-data-rules.webp)

### The palettes, validated

![The palettes, validated](../screens/style-data-palettes-validated.webp)

### The product charts

![The product charts](../screens/style-data-product-charts.webp)

## Terminal

The command line is the first interface of BigBrotr. It talks like the rest of the brand: few words, aligned numbers. A word and a symbol give the state. Color helps, but it is never the only signal.

Page: [`style/terminal.html`](terminal.html)

### How it talks

![How it talks](../screens/style-terminal-how-it-talks.webp)

### Colors

![Colors](../screens/style-terminal-colors.webp)

### Examples

![Examples](../screens/style-terminal-examples.webp)

### Logs

![Logs](../screens/style-terminal-logs.webp)

## Web interface

The interface that bigbrotr serve opens on your computer or your server. It is the monitor of the observatory: it says what it is doing, what it has seen, who served what. Here are three screens, in the style, with example data mockup.

Page: [`style/web.html`](web.html)

### Status, dark theme

![Status, dark theme](../screens/style-web-status-dark-theme.webp)

### Relay list, light theme

![Relay list, light theme](../screens/style-web-relay-list-light-theme.webp)

### An event and its provenance

![An event and its provenance](../screens/style-web-event.webp)

## Docs and sharing

Where the brand meets people who have not installed anything yet: the README on GitHub, the documentation site, the image that appears when someone shares a link.

Page: [`style/docs.html`](docs.html)

### The README

![The README](../screens/style-docs-readme.webp)

### The documentation site

![The documentation site](../screens/style-docs-documentation-site.webp)

### Share image

![Share image](../screens/style-docs-share-image.webp)

---

Screenshots are generated by `system/screens.py` into `screens/`.
