const dark = `
  --_surface: var(--pricelab-surface, #202027);
  --_subtle: var(--pricelab-subtle, #282831);
  --_ink: var(--pricelab-text, #f2eff7);
  --_muted: var(--pricelab-muted, #b7aec7);
  --_line: var(--pricelab-border, #494253);
  --_accent: var(--pricelab-accent, #c8b4ff);
  --_accent-soft: var(--pricelab-accent-soft, #36294e);
  --_contrast: var(--pricelab-on-accent, #211934);
  --_rose: var(--pricelab-cost, #f09d92);
  color-scheme: dark;
`

export const styles = `
:host {
  display: block;
  min-inline-size: 0;
  --_surface: var(--pricelab-surface, #fff);
  --_subtle: var(--pricelab-subtle, #f8f7fc);
  --_ink: var(--pricelab-text, #242033);
  --_muted: var(--pricelab-muted, #645b74);
  --_line: var(--pricelab-border, #e1dce9);
  --_accent: var(--pricelab-accent, #593da2);
  --_accent-soft: var(--pricelab-accent-soft, #eee7ff);
  --_contrast: var(--pricelab-on-accent, #fff);
  --_rose: var(--pricelab-cost, #a4473b);
  --_radius: var(--pricelab-radius, 16px);
  --_space: var(--pricelab-space, 1rem);
  color-scheme: light;
}
:host([hidden]) { display: none; }
:host([theme="dark"]) { ${dark} }
@media (prefers-color-scheme: dark) { :host([theme="auto"]) { ${dark} } }
*, *::before, *::after { box-sizing: border-box; }
.surface {
  all: initial;
  display: block;
  container-type: inline-size;
  isolation: isolate;
  border: 1px solid var(--_line);
  border-radius: var(--_radius);
  background: var(--_surface);
  color: var(--_ink);
  font: 400 0.875rem/1.5 var(--pricelab-font, ui-sans-serif, system-ui, sans-serif);
  letter-spacing: normal;
  overflow-wrap: anywhere;
  text-align: start;
  padding: calc(var(--_space) * 1.5);
}
h2, h3, p, figure, dl, dd { margin: 0; }
h2 { font-size: 1rem; line-height: 1.3; font-weight: 680; letter-spacing: -0.015em; }
h3 { font-size: 0.92rem; line-height: 1.35; font-weight: 660; }
p + p { margin-block-start: 0.35rem; }
.stack { display: grid; gap: var(--_space); }
.compact { display: grid; gap: calc(var(--_space) / 2); }
.tight { gap: 0.15rem; }
.tight > p + p { margin-block-start: 0; }
.head { display: flex; justify-content: space-between; align-items: baseline; gap: 0.45rem 1rem; flex-wrap: wrap; }
.muted, small, .meta { color: var(--_muted); }
small, .meta { font-size: 0.78rem; }
.number { display: block; font-size: clamp(1.7rem, 7cqi, 2.55rem); font-weight: 660; letter-spacing: -0.055em; line-height: 1.1; }
.num, .number { font-variant-numeric: tabular-nums; }
.negative { color: var(--_rose); }
.label { font-size: 0.8rem; font-weight: 600; color: var(--_muted); }
.stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 9rem), 1fr)); gap: var(--_space); }
.stats dd { font-weight: 640; }
.split { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 15rem), 1fr)); gap: var(--_space); }
.panel { border: 1px solid var(--_line); border-radius: calc(var(--_radius) * 0.65); padding: var(--_space); background: var(--_subtle); min-width: 0; }
.rows { display: grid; }
.row { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: baseline; gap: var(--_space); padding-block: 0.55rem; border-block-end: 1px solid var(--_line); }
.row:last-child { border: 0; padding-block-end: 0; }
.row > :last-child { text-align: end; }
a { color: var(--_accent); text-underline-offset: 0.2em; font-weight: 600; }
button, textarea, summary { font: inherit; color: inherit; }
button, textarea { border: 1px solid var(--_line); border-radius: calc(var(--_radius) * 0.48); background: var(--_surface); }
button { min-block-size: 2.75rem; padding-inline: 0.8rem; cursor: pointer; font-weight: 600; }
button:disabled { opacity: 0.65; cursor: wait; }
button.primary { background: var(--_accent); border-color: var(--_accent); color: var(--_contrast); }
button[aria-pressed="true"] { background: var(--_accent-soft); border-color: var(--_accent); }
:where(a, button, textarea, summary):focus-visible { outline: 2px solid var(--_accent); outline-offset: 3px; }
textarea { inline-size: 100%; min-block-size: 5rem; resize: vertical; padding: 0.6rem; }
label { font-size: 0.82rem; font-weight: 630; }
summary { cursor: pointer; font-weight: 640; min-block-size: 2.75rem; padding-block: 0.6rem; }
details[open] > summary { margin-block-end: 0.35rem; }
.legend { display: flex; flex-wrap: wrap; gap: 0.35rem; }
.legend button { display: inline-flex; align-items: center; gap: 0.4rem; min-block-size: 2.75rem; color: var(--_ink); font-size: 0.78rem; }
.swatch { display: inline-block; inline-size: 0.58rem; block-size: 0.58rem; border-radius: 0.16rem; background: var(--_series); }
.plot { display: grid; gap: 0.6rem; border-block-start: 1px solid var(--_line); padding-block-start: 0.7rem; }
.plot-row { display: grid; grid-template-columns: minmax(4rem, 0.55fr) minmax(0, 1.45fr) max-content; align-items: center; gap: 0.4rem 0.75rem; }
.plot-row .num { text-align: end; font-size: 0.76rem; }
.track { height: 0.5rem; position: relative; background: var(--_accent-soft); border-radius: 10rem; }
.bar { position: absolute; inset-block: 0; border-radius: inherit; background: var(--_series); }
.bar-zero { inline-size: 1px !important; }
.meter { grid-column: 1 / -1; block-size: 0.5rem; background: var(--_accent-soft); border-radius: 10rem; overflow: hidden; }
.meter-fill { block-size: 100%; background: var(--_accent); border-radius: inherit; }
.meter-fill.over { background: var(--_rose); }
.line { display: inline-flex; inline-size: calc(100% - 1.25em); justify-content: space-between; gap: var(--_space); vertical-align: top; }
.line > .num { flex: none; }
.pill { color: var(--_accent); background: var(--_accent-soft); border-radius: 10rem; padding: 0.2rem 0.6rem; font-size: 0.75rem; font-weight: 650; }
.tail { border-block-start: 1px solid var(--_line); padding-block-start: var(--_space); }
.status { color: var(--_muted); }
[role="alert"] { color: var(--_rose); }
.align-start { justify-self: start; }
@container (max-width: 21rem) {
  .plot-row { grid-template-columns: minmax(0, 1fr) auto; }
  .plot-row .track { grid-column: 1 / -1; grid-row: 2; }
}
@media (forced-colors: active) { .bar, .swatch, .meter-fill { background: ButtonText; forced-color-adjust: none; } .meter { border: 1px solid ButtonText; } }
`
