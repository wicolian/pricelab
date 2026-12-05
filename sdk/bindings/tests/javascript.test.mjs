import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import test from 'node:test'
import { Client, createOfflinePricing } from '../../typescript/src/index.ts'

const require = createRequire(import.meta.url)
const dir = new URL('../../../server/pricing/tests/golden/', import.meta.url)
const read = (url) => JSON.parse(readFileSync(url, 'utf8'))
const cases = read(new URL('./cases.json', import.meta.url))
const fixture = read(new URL(`${cases.contract}.json`, dir))
const { contract, usage } = fixture
const request = (golden) => ({
  contract: golden.contract,
  period: { usage: golden.usage, to: golden.billed_through },
})
const margin = { contract, period: { usage, to: cases.margin.to }, cost_cents: cases.margin.cost_cents }
const bindingName = process.env.PRICELAB_BINDING
assert.ok(['node', 'wasm', 'api'].includes(bindingName))

test(`the ${bindingName} sdk prices the checked-in contract fixtures`, async () => {
  let client
  let binding
  if (bindingName === 'wasm') {
    binding = await import('../../wasm/pkg/pricelab_wasm.js')
    const bytes = readFileSync(new URL('../../wasm/pkg/pricelab_wasm_bg.wasm', import.meta.url))
    await binding.default({ module_or_path: bytes })
  } else if (bindingName === 'node') {
    binding = require('../../node')
  }

  const goldenByContract = new Map(readdirSync(dir).sort().map((name) => {
    const golden = read(new URL(name, dir))
    return [golden.contract.id, golden]
  }))
  assert.ok(goldenByContract.size >= 14)

  if (binding) {
    client = new Client({
      url: 'https://fixture.invalid',
      ...(bindingName === 'wasm' ? { offline: binding } : {}),
      fetch: () => assert.fail('offline pricing must never send an HTTP request'),
    })
    const call = (name, input) => JSON.parse(binding[name](JSON.stringify(input)))
    const { from, to, rounding, total } = cases.book
    assert.equal(call('priceBook', { plan: contract.list, usage, from, to, rounding }).total, total)
    assert.deepEqual(call('quotePrice', cases.quote.input), cases.quote.output)
    assert.equal(binding.quotePrice(cases.wide_quote.input), cases.wide_quote.output)
    assert.throws(() => createOfflinePricing(binding).quotePrice({
      expected_cost_micros: 100_000_000, target_margin_pct: '99.999999999999',
    }), /outside the JavaScript safe range/)
    const { record, now, keep, ignore } = cases.audr
    assert.deepEqual(call('validateAudr', { record, now }), keep)
    assert.deepEqual(call('validateAudr', { record: { ...record, attribution: {} }, now }), ignore)
    assert.throws(() => binding.priceContract('{'), /invalid request JSON/)
    const overflow = JSON.stringify({ record, now }).replace(
      '"input_tokens":10', '"input_tokens":9223372036854775807,"cache_read_tokens":1',
    )
    assert.throws(() => binding.validateAudr(overflow), /combined token count/)
    await assert.rejects(client.priceContract({
      contract, period: { usage: [{ ...usage[0], quantity: -1 }], to: fixture.billed_through },
    }), /usage.*negative/)
  } else {
    // Use the checked-in response and inspect the outgoing SDK request at its HTTP boundary.
    client = new Client({
      url: 'https://fixture.invalid',
      apiKey: 'fixture-credential',
      fetch: async (url, options) => {
        assert.equal(options.headers.authorization, 'Bearer fixture-credential')
        assert.equal(options.method, 'POST')
        const input = JSON.parse(options.body)
        if (new URL(url).pathname === '/v1/contracts') {
          const golden = goldenByContract.get(input.contract.id)
          assert.deepEqual(input, request(golden))
          return Response.json({ statement: golden.statement })
        }
        assert.equal(new URL(url).pathname, '/v1/whatif')
        assert.deepEqual(input, {
          current: contract, proposed: contract, period: margin.period, cost_cents: margin.cost_cents,
        })
        return Response.json({ current: {
          revenue_cents: cases.margin.revenue_cents,
          cost_cents: cases.margin.cost_cents,
          margin_pct: cases.margin.margin_pct,
          statement: { ...fixture.statement, invoices: [fixture.statement.invoices[0]], total: cases.margin.revenue_cents },
        } })
      },
    })
  }

  for (const golden of goldenByContract.values()) {
    assert.deepEqual(await client.priceContract(request(golden)), golden.statement, golden.contract.id)
  }
  const result = await client.customerMargin(margin)
  assert.equal(result.revenue_cents, cases.margin.revenue_cents)
  assert.equal(result.cost_cents, cases.margin.cost_cents)
  assert.equal(result.margin_pct, cases.margin.margin_pct)
  assert.deepEqual(result.statement.invoices[0], fixture.statement.invoices[0])
  console.log(`${bindingName}: ${goldenByContract.size} contracts matched every invoice and line`)
})
