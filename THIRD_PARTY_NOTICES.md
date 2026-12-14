# Third-party Notices

Clovy release artifacts may bundle third-party software. Keep upstream license
and notice files with redistributed source or binary builds.

## Hermes Agent

Production desktop builds bundle Hermes Agent from
<https://github.com/NousResearch/hermes-agent> at the commit pinned in
`src-tauri/src/hermes_bridge.rs`. Hermes Agent is licensed under the MIT
License.

The Hermes bundle script preserves upstream license and notice files under
`Contents/Resources/native/hermes/hermes-agent/` in the macOS app bundle and
writes an index at
`Contents/Resources/native/hermes/third_party_notices/THIRD_PARTY_NOTICES.txt`.

The pinned Hermes Agent tarball currently includes additional license or notice
files for bundled plugins and skills. Preserve those files when redistributing
the bundled runtime.

## Mossline Thinking Orbs

The original `engine.es.js` and its runtime chunk come from the published
`thinking-orbs@0.3.2` package by Jakub Antalik. The MIT license is in
`src/mossline/orbs/LICENSE`.

## grokbot-core

The Grok connector in Clovy's Rust core (`desktop/src/grok/`) ports logic from
`grokbot-core` 0.5.1 (<https://github.com/Nuncio-hq/grokbot-cli>): the Connect
wire, the transcript parser, the sign-in stores and token refresh. grokbot-core
is licensed under the MIT License, Copyright (c) 2026 Nuncio. Clovy no longer
bundles the grokbot CLI or a Node.js runtime; only the ported logic ships.

## Agent icons

The agent icons in `public/agent-icons/` identify their respective services.
The artwork belongs to its respective rights holders. Mossline uses resized
copies of the following published artwork.

- [Instinct touch icon](https://instinct.com/apple-touch-icon.png)
- [Fo by Wajo Google Play icon](https://play.google.com/store/apps/details?id=ai.wajo.mobile)
- [OpenAI Dots product artwork](https://chatgpt.com/features/dots/)
- [Grok Bot App Store icon](https://apps.apple.com/us/app/grok-bot/id6794501026)
