import '../dist/elements.js'
import { config, shell, theme } from './shell.js'

for (const group of shell()) {
  for (const name of group.names) {
    const view = document.createElement(`pricelab-${name}`)
    view.setAttribute('theme', theme)
    view.config = config
    group.mount.append(view)
  }
}
