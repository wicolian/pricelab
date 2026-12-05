import assert from 'node:assert/strict'
import { test } from 'node:test'
import { EmbedError } from '../dist/client.js'
import { assign, failureText } from '../dist/elements.js'

test('after a good renewal the failure message comes from the final error', () => {
  const outage = failureText('customer', new EmbedError(502, 'upstream_error'), false, true)
  assert.equal(outage.text, 'We couldn’t load this view.')
  assert.equal(outage.expired, false)
  const missing = failureText('customer', new EmbedError(409, 'not_ready'), false, true)
  assert.equal(missing.text, 'Your billing details aren’t available yet.')
  assert.equal(missing.empty, true)
  const off = failureText('margin', new EmbedError(403, 'flag_off'), false, true)
  assert.equal(off.text, 'This view hasn’t been enabled for your workspace.')
})

test('expiry is shown only when renewal failed or the renewed token was refused', () => {
  assert.equal(failureText('customer', new EmbedError(401, 'invalid_key'), false, true).expired, true)
  assert.equal(failureText('customer', new Error('host could not renew'), true, true).text,
    'This billing link has expired.')
  assert.equal(failureText('customer', new EmbedError(401, 'invalid_key'), false, false).expired, false)
})

test('leaving a rehearsal clears the preview before the live config is set', () => {
  const writes = []
  let preview = { data: {} }
  let config
  const element = {
    get preview() { return preview },
    set preview(value) { writes.push(['preview', value]); preview = value },
    get config() { return config },
    set config(value) { writes.push(['config', value]); config = value },
  }
  const live = { apiBase: 'https://billing-api.example', getToken: async () => ({}) }
  assign(element, live, undefined)
  assert.deepEqual(writes, [['preview', undefined], ['config', live]])
  assert.equal(element.preview, undefined)
})
