# Pipit terminal fonts

Unmodified upstream fonts are embedded in the application and registered only
with its text system. They do not install into the operating system.

| Family | Included faces | Upstream | License |
| --- | --- | --- | --- |
| JetBrains Mono | Regular, Bold, Italic, Bold Italic | https://github.com/JetBrains/JetBrainsMono | SIL OFL 1.1 (`jetbrains-mono/OFL.txt`) |
| Fira Code 6.2 | Regular, Bold | https://github.com/tonsky/FiraCode/releases/tag/6.2 | SIL OFL 1.1 (`fira-code/OFL.txt`) |
| IBM Plex Mono | Regular, Bold, Italic, Bold Italic | https://github.com/google/fonts/tree/main/ofl/ibmplexmono | SIL OFL 1.1 (`ibm-plex-mono/OFL.txt`) |
| Source Code Pro | Regular, Bold, Italic, Bold Italic | https://github.com/adobe-fonts/source-code-pro/tree/release | SIL OFL 1.1 (`source-code-pro/OFL.txt`) |
| Hack | Regular, Bold, Italic, Bold Italic | https://github.com/source-foundry/Hack | MIT / Bitstream Vera (`hack/LICENSE.txt`) |
| Inconsolata | Variable regular/upright | https://github.com/google/fonts/tree/main/ofl/inconsolata | SIL OFL 1.1 (`inconsolata/OFL.txt`) |
| JetBrainsMono Nerd Font Mono | Regular, symbol fallback only | https://github.com/ryanoasis/nerd-fonts/tree/master/patched-fonts/JetBrainsMono/Ligatures | SIL OFL for JetBrains Mono, MIT for Nerd Fonts; component glyph licenses and attribution (`nerd-symbols/THIRD_PARTY_NOTICES.md`) |

The copyright and license notices are retained alongside the binaries and embedded
in the application. Fira Code does not ship an italic face; style resolution uses
the platform's normal behavior. The symbol font supplements all primary families
and is intentionally excluded from the primary font picker.

The symbol fallback contains Latin glyphs because GPUI requires an `m` glyph
when loading a face. Private-use glyphs explicitly use this fallback when the
chosen primary font lacks them; user-installed patched fonts keep their own glyphs.
