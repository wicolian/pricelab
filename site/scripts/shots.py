# crops the live demo's screens to the one part each caption talks about, so the text stays readable.
# every shot is taken twice: at a 760 px wide window for desktop columns and at 390 px for phones,
# in light and dark. the app lays itself out for that width, so its text keeps its real size.
# needs agent-browser and python with pillow. writes public/shots/*.webp and content/shots.json.
# run from site/: python3 scripts/shots.py [demo url]
import json
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from PIL import Image

DEMO = (sys.argv[1] if len(sys.argv) > 1 else 'https://pricelab.kelashik.workers.dev').rstrip('/')
SITE = Path(__file__).resolve().parent.parent
OUT = SITE / 'public' / 'shots'
SESSION = 'pricelab-site-shots'

# name: (path, [first, last] selectors on desktop, [first, last] on a phone)
SHOTS = {
    'margin': ('/margin', ['.tile.hero', '.figures.three'], ['.tile.hero', '.tile.hero']),
    'replay': ('/replay', ['.page > .card.pad', '.page > .card.pad'], ['.page > .card.pad', '.page > .card.pad']),
    'switch': ('/switch', ['.why-card', '.why-card'], ['.why-card', '.why-card']),
    'models': ('/models', ['.rec-card', '.card.model.rec'], ['.rec-card', '.rec-card']),
    'invoices': ('/invoices', ['.inv-head', '.inv-qs'], ['.inv-head', '.inv-card']),
    'customer': (None, ['.cinv-head', '.inv-card'], ['.cinv-head', '.inv-card']),
}
WIDTHS = {'': 760, '-phone': 390}

# draws an invisible box around the region (12 px of page around it) so agent-browser can shoot just that
REGION = """(() => {
  const [a, b] = %s.map((s) => document.querySelector(s))
  if (!a || !b) return 'missing'
  const r1 = a.getBoundingClientRect(), r2 = b.getBoundingClientRect(), pad = 12
  const top = Math.min(r1.top, r2.top) - pad + scrollY, left = Math.min(r1.left, r2.left) - pad
  const right = Math.max(r1.right, r2.right) + pad, bottom = Math.max(r1.bottom, r2.bottom) + pad + scrollY
  document.getElementById('__shot')?.remove()
  const d = document.createElement('div')
  d.id = '__shot'
  Object.assign(d.style, { position: 'absolute', top: top + 'px', left: Math.max(0, left) + 'px',
    width: Math.min(innerWidth, right) - Math.max(0, left) + 'px', height: bottom - top + 'px', pointerEvents: 'none', zIndex: 0 })
  document.body.append(d)
  return 'ok'
})()"""


def ab(*args):
    r = subprocess.run(['agent-browser', '--session', SESSION, *args], capture_output=True, text=True, timeout=90)
    if r.returncode:
        raise SystemExit(f"agent-browser {' '.join(args)}: {r.stderr or r.stdout}")
    return r.stdout.strip()


def customer_link():
    # the Invoices screen makes a customer's link; catch the address it would open in a new tab
    ab('set', 'viewport', '1280', '900')
    ab('open', f'{DEMO}/invoices')
    time.sleep(4)
    ab('eval', "window.__u=null; window.open=(u)=>{window.__u=u; return null}; [...document.querySelectorAll('button')].find(b=>/Customer view/.test(b.textContent)).click(); 'ok'")
    time.sleep(3)
    path = json.loads(ab('eval', 'window.__u'))
    if not path:
        raise SystemExit('no customer link from the Invoices screen')
    return path


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    sizes = {}
    tmp = Path(tempfile.mkdtemp())
    try:
        links = {'customer': customer_link()}
        for name, (path, wide, narrow) in SHOTS.items():
            url = DEMO + (path or links[name])
            for suffix, width in WIDTHS.items():
                sel = wide if suffix == '' else narrow
                for theme in ('light', 'dark'):
                    ab('set', 'viewport', str(width), '2000', '2')
                    ab('set', 'media', theme)
                    ab('open', url)
                    time.sleep(4)
                    if json.loads(ab('eval', REGION % json.dumps(sel))) != 'ok':
                        raise SystemExit(f'{name}{suffix}: {sel} not on {url}')
                    png = tmp / f'{name}-{theme}{suffix}.png'
                    ab('screenshot', '#__shot', str(png))
                    img = Image.open(png).convert('RGB')
                    img.save(OUT / f'{name}-{theme}{suffix}.webp', 'webp', quality=84, method=6)
                    sizes[f'{name}{suffix}'] = list(img.size)
                    print(f'{name}-{theme}{suffix}.webp {img.size[0]}x{img.size[1]}')
    finally:
        subprocess.run(['agent-browser', '--session', SESSION, 'close'], capture_output=True)
    (SITE / 'content' / 'shots.json').write_text(json.dumps(sizes, indent=2, sort_keys=True) + '\n')


if __name__ == '__main__':
    main()
