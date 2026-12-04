import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import '@fontsource-variable/inter'
import '@fontsource-variable/geist-mono'
import './styles.css'
import App from './App'
import CustomerInvoice from './pages/CustomerInvoice'

// a customer's invoice link has no app around it: no nav, no workspace
const inv = location.pathname.match(/^\/i\/([A-Za-z0-9_-]+)\/?$/)

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    {inv ? <CustomerInvoice token={inv[1]} /> : <App />}
  </StrictMode>,
)
