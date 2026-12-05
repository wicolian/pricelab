import { createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { CustomerUsage, Harness, Ledger, Margin, Ontology, Pricing } from '../dist/index.js'
import { config, shell, theme } from './shell.js'

const views = { customer: CustomerUsage, harness: Harness, ledger: Ledger, margin: Margin, ontology: Ontology, pricing: Pricing }
for (const group of shell()) {
  createRoot(group.mount).render(group.names.map(name => createElement(views[name], { key: name, config, theme })))
}
