const test = require('node:test');
const assert = require('node:assert/strict');

test('voice setup mints a credential and obtains the selected bot session', async () => {
  const { startVoiceSession } = await import('./grok_voice.mjs');
  const calls = [];
  const server = {
    async call(method, body, options) {
      calls.push({method, body, options});
      if (method === 'MintSandVoiceCallSecret') return {
        clientSecret: 'short-lived-test-secret', expiresAtUnixSeconds: '1800000000',
        model: 'grok-voice-latest', websocketUrl: 'wss://api.x.ai/v1/realtime',
      };
      return {instructions: 'Speak naturally.', tools: [{name: 'search_conversations'}],
        greeting: {direction: 'Open briefly.', withLandedWork: 'ignored'}, userFirstGraceMs: 3000};
    },
  };

  const result = await startVoiceSession(server, {
    agentId: 'agent-uuid', agentName: 'Research', spokenLanguage: 'en',
  });
  assert.equal(result.credential.clientSecret, 'short-lived-test-secret');
  assert.deepEqual(result.session.tools, [{name: 'search_conversations'}]);
  assert.equal(result.session.greeting, 'Open briefly.');
  assert.equal(result.session.userFirstGraceMs, 3000);
  assert.deepEqual(calls.map(({method}) => method).sort(), [
    'MintSandVoiceCallSecret', 'VoiceCallHarnessSession',
  ]);
  assert.deepEqual(calls[1].body, {
    agentId: 'agent-uuid', agentName: 'Research', spokenLanguage: 'en',
  });
  assert.ok(calls.every(({options}) => options.confirmed === true));
});

test('voice credentials reject endpoints outside xAI', async () => {
  const { voiceCredentialPayload } = await import('./grok_voice.mjs');
  assert.throws(() => voiceCredentialPayload({
    clientSecret: 'test', expiresAtUnixSeconds: 1800000000,
    model: 'grok-voice-latest', websocketUrl: 'wss://attacker.invalid/realtime',
  }), /unsupported voice endpoint/);
});

test('voice tools are pinned to the native harness method', async () => {
  const { invokeVoiceTool } = await import('./grok_voice.mjs');
  const calls = [];
  const server = {call: async (...args) => { calls.push(args); return {kind: 1, output: {ok: true}}; }};
  const request = {
    agentId: 'agent-uuid', callId: 'call-uuid', name: 'search_conversations', input: {query: 'test'},
    line: {theyJustTalked: true, newsOwed: false, receiptOwed: false, alreadySpokeThisTurn: false},
  };

  assert.deepEqual(await invokeVoiceTool(server, request), {kind: 1, output: {ok: true}});
  assert.deepEqual(calls[0], [
    'VoiceCallHarnessTool', {...request}, {confirmed: true, timeoutMs: 20000},
  ]);
});
