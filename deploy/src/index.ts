import { Container, getContainer } from '@cloudflare/containers';

interface Env {
  APP: DurableObjectNamespace<AppContainer>;
  // Worker secrets, set by the deploy workflow. They go only into the container's env.
  STRIPE_DEMO_KEY?: string;
  OPENAI_DEMO_KEY?: string;
  METRONOME_DEMO_KEY?: string;
  STRIPE_DEMO_WEBHOOK_SECRET?: string;
  // set by the deploy workflow, so every deploy starts a fresh container on the new image
  DEPLOY_ID?: string;
}

// The public demo: the server's own workspace shows the tutorly demo data, view only.
// It builds the margin check, the pricing models and one replay at every start (the
// container has no disk). Visitors can connect their own Stripe sandbox; those keys live
// only in the container's memory, for at most 6 idle hours.
export class AppContainer extends Container<Env> {
  defaultPort = 8080;
  sleepAfter = '2h';

  constructor(ctx: DurableObject['ctx'], env: Env) {
    super(ctx, env);
    const secret = (name: string, value?: string) => (value ? { [name]: value } : {});
    this.envVars = {
      PUBLIC_URL: 'https://pricelab.kelashik.workers.dev',
      PRICELAB_DEFAULT_READONLY: 'on',
      PRICELAB_SCOPE: 'app=tutorly',
      LLM_MODEL: 'gpt-6-luna',
      RUST_LOG: 'info',
      ...secret('STRIPE_SECRET_KEY', env.STRIPE_DEMO_KEY),
      ...secret('OPENAI_API_KEY', env.OPENAI_DEMO_KEY),
      ...secret('METRONOME_API_KEY', env.METRONOME_DEMO_KEY),
      ...secret('STRIPE_WEBHOOK_SECRET', env.STRIPE_DEMO_WEBHOOK_SECRET),
    };
  }
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    // every visitor reaches the same instance, where their workspace lives
    return getContainer(env.APP, `main-${env.DEPLOY_ID ?? 'local'}`).fetch(request);
  },
};
