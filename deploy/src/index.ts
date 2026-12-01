import { Container, getContainer } from '@cloudflare/containers';

interface Env {
  PRICELAB: DurableObjectNamespace<Pricelab>;
}

// The public demo holds no keys of its own. Visitors paste their own Stripe
// sandbox key; it lives only in the container's memory, for at most 6 idle hours.
export class Pricelab extends Container<Env> {
  defaultPort = 8080;
  sleepAfter = '2h';
  envVars = {
    PUBLIC_URL: 'https://pricelab.kelashik.workers.dev',
    PRICELAB_DEFAULT_READONLY: 'on',
    RUST_LOG: 'info',
  };
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    // every visitor reaches the same instance, where their workspace lives
    return getContainer(env.PRICELAB, 'main').fetch(request);
  },
};
