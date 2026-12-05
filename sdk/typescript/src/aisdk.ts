// Vercel AI SDK language model middleware. Use it with wrapLanguageModel:
//   const model = wrapLanguageModel({ model: openai('gpt-6-luna'), middleware: pricelab.middleware() })
// The customer comes from providerOptions.pricelab.customer on the call, or
// from withCustomer() and run.with(). Only the result's usage numbers and
// model id are read, never the prompt or the text.

import type { Pricelab, Run } from './client.ts'

export interface MiddlewareOptions {
  specificationVersion?: 'v2' | 'v3' | 'v4'
  /** a cheaper model id pricelab may answer with, mapped to the AI SDK model to call instead */
  models?: Record<string, any>
}

export function middleware(h: Pricelab, opts: MiddlewareOptions = {}) {
  const who = (params: any): Run | undefined => {
    const p = params?.providerOptions?.pricelab
    if (p?.customer) return h.run(String(p.customer), { feature: p.feature, runId: p.runId, runType: 'single_call' })
    return h.runFor()
  }
  const pick = async (run: Run | undefined, model: any) => {
    if (!run) return model
    const want = await h.decide(run.customer, model.modelId)
    if (want === model.modelId) return model
    const cheaper = opts.models?.[want]
    if (!cheaper) return model
    return cheaper
  }
  const modelOf = (use: any, res: any): string => res?.response?.modelId ?? use.modelId
  return {
    specificationVersion: opts.specificationVersion ?? 'v4',
    wrapGenerate: async ({ doGenerate, params, model }: any) => {
      const run = who(params)
      const use = await pick(run, model)
      const started = Date.now()
      const res = use === model ? await doGenerate() : await use.doGenerate(params)
      if (run) h.recordCall(run, { model: modelOf(use, res), provider: use.provider }, res, started)
      return res
    },
    wrapStream: async ({ doStream, params, model }: any) => {
      const run = who(params)
      const use = await pick(run, model)
      const started = Date.now()
      const out = use === model ? await doStream() : await use.doStream(params)
      if (!run) return out
      let finish: any
      let modelId: string | undefined
      const stream = out.stream.pipeThrough(
        new TransformStream({
          transform(part: any, c) {
            if (part?.type === 'finish') finish = part
            else if (part?.type === 'response-metadata' && part.modelId) modelId = part.modelId
            c.enqueue(part)
          },
          flush() {
            h.recordCall(run, { model: modelId ?? use.modelId, provider: use.provider }, finish ?? {}, started)
          },
        }),
      )
      return { ...out, stream }
    },
  }
}
