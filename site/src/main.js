import './site.css'

// copy buttons: <button data-copy="text">. says "Copied" in place, and says so to screen readers
for (const btn of document.querySelectorAll('button[data-copy]')) {
  const label = btn.textContent
  btn.addEventListener('click', async () => {
    const text = btn.dataset.copy
    let ok = false
    try {
      await navigator.clipboard.writeText(text)
      ok = true
    } catch {
      // no clipboard (http, old browser): select the text so a long press or ctrl+c works
      const code = btn.parentElement?.querySelector('code')
      if (code) {
        const range = document.createRange()
        range.selectNodeContents(code)
        const sel = window.getSelection()
        sel?.removeAllRanges()
        sel?.addRange(range)
      }
    }
    btn.textContent = ok ? 'Copied' : 'Selected, press copy'
    clearTimeout(btn._t)
    btn._t = setTimeout(() => (btn.textContent = label), 2200)
  })
}

// the red pen: one ring, drawn once around the worst customer's margin. the only motion on the page
const pen = document.getElementById('pen')
if (pen) {
  const svgNS = 'http://www.w3.org/2000/svg'
  const svg = document.createElementNS(svgNS, 'svg')
  svg.setAttribute('class', 'pen-ring')
  svg.setAttribute('aria-hidden', 'true')
  const path = document.createElementNS(svgNS, 'path')
  path.setAttribute('pathLength', '1')
  svg.append(path)
  pen.append(svg)
  const draw = () => {
    const { width: w, height: h } = svg.getBoundingClientRect()
    if (!w || !h) return
    svg.setAttribute('viewBox', `0 0 ${w} ${h}`)
    const x = (f) => (f * w).toFixed(1)
    const y = (f) => (f * h).toFixed(1)
    // a loose hand ring: starts top left, goes round once and overshoots a little
    path.setAttribute(
      'd',
      `M${x(0.14)} ${y(0.12)} C ${x(0.42)} ${y(-0.04)}, ${x(0.94)} ${y(0.04)}, ${x(0.98)} ${y(0.46)} ` +
        `C ${x(1.01)} ${y(0.86)}, ${x(0.6)} ${y(1)}, ${x(0.3)} ${y(0.94)} ` +
        `C ${x(0.05)} ${y(0.88)}, ${x(-0.01)} ${y(0.55)}, ${x(0.05)} ${y(0.3)} C ${x(0.09)} ${y(0.16)}, ${x(0.22)} ${y(0.08)}, ${x(0.34)} ${y(0.08)}`,
    )
  }
  draw()
  window.addEventListener('resize', draw)
  const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches
  if (!still && 'animate' in path) {
    path.style.strokeDasharray = '1'
    path.animate([{ strokeDashoffset: 1 }, { strokeDashoffset: 0 }], {
      duration: 700,
      delay: 450,
      easing: 'cubic-bezier(0.3, 0, 0.2, 1)',
      fill: 'both',
    })
  }
}
