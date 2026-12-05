import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [react()],
  server: {
    port: 5180,
    proxy: Object.fromEntries(['/api', '/v1', '/auth'].map((path) => [
      path, process.env.PRICELAB_API ?? 'http://127.0.0.1:8080',
    ])),
  },
})
