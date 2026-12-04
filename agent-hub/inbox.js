'use strict';

const orbEngine = globalThis.exports;
delete globalThis.exports;

const AGENTS = {
  instinct: {
    name: 'Instinct', mark: 'I', transport: 'iMessage', title: 'Make room for what matters',
    thread: [
      ['self', 'I have a packed morning. Can you pull out the three things that actually need me?'],
      ['reply', 'Start with the proposal review, then send the scope note. Keep a block open for the handoff. The research notes can wait until Friday.'],
      ['self', 'Good. Can you make that into a short checklist?'],
      ['reply', '• Review the proposal before 10\n• Send the scope note right after\n• Keep 30 minutes open for the handoff'],
    ],
    answer: 'Here’s a simpler next step: block the first half hour for the priority that needs your attention, then handle the rest in one pass.',
    wait: 3400,
  },
  fo: {
    name: 'Fo', mark: 'f', transport: 'iMessage', title: 'A follow-up, in your voice',
    thread: [
      ['self', 'Help me follow up after yesterday’s meeting. Two lines, friendly.'],
      ['reply', 'Thanks for making time yesterday. I’ll send the revised scope tomorrow so we can agree on the next steps.'],
      ['self', 'A little warmer?'],
      ['reply', 'Really enjoyed talking yesterday. I’ll send a cleaner version of the scope tomorrow so we can pick it up from there.'],
    ],
    answer: 'I’d send this: “Really enjoyed the conversation. I’ll send the revised scope tomorrow, and we can take it from there whenever you’ve had a look.”',
    wait: 14800,
  },
  dot: {
    name: 'Dot', mark: '●', transport: 'ChatGPT Dots', title: 'A little more clarity',
    thread: [
      ['self', 'Pull my notes together for tomorrow’s review.'],
      ['activity', [
        {label: 'Read review notes', detail: 'Collected the decisions and open questions from the sample notes.'},
        {label: 'Organize decisions', detail: 'Grouped the items by owner.'},
        {label: 'Draft agenda', detail: 'Put the decision on scope first.'},
        {label: 'Check open questions', detail: 'One item is still waiting on a date.'},
      ]],
      ['reply', 'Start with the scope decision. Then confirm who owns the pilot and what date works. I’ve kept the open questions under the agenda so they’re easy to find.'],
    ],
    answer: 'Keep the review to three points: what we decided, what still needs an owner, and what we can test this week.',
    wait: 3900,
  },
  grok: {
    name: 'Grok Bot', mark: '✦', transport: 'Nuncio', title: 'Pick up where you left off',
    thread: [
      ['self', 'Give me the short version of the launch prep.'],
      ['reply', 'The checklist is ready. The release note is drafted, and the demo still needs one pass before it’s shared.'],
      ['activity', [{label: 'Confirm before sharing', status: 'waiting', detail: 'Review the sample approval in this conversation before the agent shares the draft.'}]],
    ],
    answer: 'Latest status: the draft is ready for review. Open the checklist first and confirm the demo before sharing it.',
    wait: 4400,
  },
};

const PROVIDERS = {
  imessage: {
    name: 'iMessage', icon: '✦', agents: ['instinct', 'fo'], sub: 'Instinct and Fo',
    prompt: 'Use your Messages account',
    hint: 'One Messages permission check enables both chats. You can connect either conversation first.',
    choose: 'Choose your iMessage chats',
  },
  dot: {
    name: 'ChatGPT Dot', icon: '●', agents: ['dot'], sub: 'Your primary Dot',
    prompt: 'Use your ChatGPT account',
    hint: 'Once the local bridge is ready, sign in with the account that owns your Dot.',
    choose: 'Confirm your primary Dot',
  },
  grok: {
    name: 'Grok Bot', icon: '✧', agents: ['grok'], sub: 'Your existing Grok bot',
    prompt: 'Check your Grok sign-in',
    hint: 'Mossline can reuse the Nuncio sign-in stored on this Mac.',
    choose: 'Choose your Grok bot',
  },
};

const $ = id => document.getElementById(id);
const workspace = document.querySelector('.workspace');
const darkPreference = matchMedia('(prefers-color-scheme: dark)');
const time = new Intl.DateTimeFormat(undefined, {hour: 'numeric', minute: '2-digit'});
const day = new Intl.DateTimeFormat(undefined, {month: 'long', day: 'numeric'});
const openedActivity = new Set();
const storageKey = 'mossline-preview-sage-v1';
const now = () => new Date().toISOString();
const idFor = () => globalThis.crypto?.randomUUID?.() || String(Date.now()) + Math.random();

function readStorage(key) {
  try { return JSON.parse(sessionStorage.getItem(key)) || {}; }
  catch { return {}; }
}

function saveStorage(key, data) {
  try { sessionStorage.setItem(key, JSON.stringify(data)); }
  catch { /* The current tab still works when storage is unavailable. */ }
}

function fixtures() {
  return Object.fromEntries(Object.entries(AGENTS).map(([id, agent], offset) => [
    id, agent.thread.map(([kind, data], index) => ({
      id: id + '-fixture-' + index,
      self: kind === 'self',
      timestamp: new Date(Date.now() - (20 + offset * 8 - index) * 60000).toISOString(),
      ...(kind === 'activity' ? {activity: data} : {text: data}),
    })),
  ]));
}

const saved = readStorage(storageKey);
const hashAgent = location.hash.slice(1);
const state = {
  agent: Object.hasOwn(AGENTS, hashAgent) ? hashAgent : 'instinct',
  demo: true,
  server: false,
  sample: saved.sample || fixtures(),
  linked: saved.linked || [],
  unread: saved.unread || {fo: true, dot: true},
  theme: saved.theme,
  drafts: {preview: saved.drafts || {}, live: {}},
  live: {},
  statuses: {},
  pending: {},
  alerts: {},
  beeper: '',
  setup: null,
};

if (Object.hasOwn(AGENTS, hashAgent)) workspace.dataset.pane = 'chat';
const orb = createOrb($('waiting-orb'), orbEngine);
let threadSignature = '';
let refreshBusy = false;
let waitingTimer = 0;
let composerWidth = 0;
let displayedThread = '';

function savePreview() {
  saveStorage(storageKey, {
    sample: state.sample, linked: state.linked, unread: state.unread, drafts: state.drafts.preview, theme: state.theme,
  });
}

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function button(text, className, action) {
  const node = element('button', className, text);
  node.type = 'button';
  node.addEventListener('click', action);
  return node;
}

function avatar(id) {
  const icon = element('span', 'avatar', AGENTS[id].mark);
  icon.dataset.agent = id;
  icon.setAttribute('aria-hidden', 'true');
  return icon;
}

function statusOf(id) {
  if (state.demo) return {ready: true, label: state.linked.includes(id) ? 'Connected in preview' : 'Preview'};
  return state.statuses[id] || {ready: false, label: 'Checking…'};
}

function messagesFor(id) {
  return (state.demo ? state.sample : state.live)[id] || [];
}

function drafts() {
  return state.drafts[state.demo ? 'preview' : 'live'];
}

function applyTheme() {
  const theme = state.theme || (darkPreference.matches ? 'dark' : 'light');
  document.documentElement.dataset.theme = theme;
  $('theme').setAttribute('aria-label', theme === 'dark' ? 'Switch to light appearance' : 'Switch to dark appearance');
  orb.refresh();
}

function renderSidebar() {
  const query = $('search').value.trim().toLowerCase();
  const activeRow = document.activeElement?.closest('#agents button')?.dataset.agent;
  const rows = [];
  for (const [id, agent] of Object.entries(AGENTS)) {
    const messages = messagesFor(id);
    const last = messages.findLast(message => message.text);
    const found = (agent.name + ' ' + agent.transport).toLowerCase().includes(query)
      || messages.some(message => message.text?.toLowerCase().includes(query));
    if (!found) continue;
    const row = button('', 'agent-row', () => choose(id));
    row.dataset.agent = id;
    row.setAttribute('aria-label', agent.name + (state.unread[id] ? ', unread' : ''));
    if (id === state.agent) row.setAttribute('aria-current', 'page');
    const copy = element('span');
    copy.append(element('strong', '', agent.name), element('small', '', last?.text || agent.transport));
    row.append(avatar(id), copy);
    if (state.unread[id]) row.append(element('span', 'row-status'));
    rows.push(row);
  }
  $('agents').replaceChildren(...rows);
  if (!rows.length) $('agents').append(element('p', 'rail-empty', 'No matching conversations.'));
  if (activeRow) rows.find(row => row.dataset.agent === activeRow)?.focus({preventScroll: true});
  $('rail-mode').textContent = state.demo ? 'Preview workspace' : 'Local inbox';
}

function renderDetails() {
  const id = state.agent;
  const agent = AGENTS[id];
  const profile = element('div', 'profile');
  profile.append(avatar(id), element('h3', '', agent.name), element('p', '', 'Your conversation from ' + agent.transport + '.'));
  const facts = element('dl', 'facts');
  for (const [label, value] of [['Channel', agent.transport], ['Status', statusOf(id).label]]) {
    const row = element('div');
    row.append(element('dt', '', label), element('dd', '', value));
    facts.append(row);
  }
  $('details-content').replaceChildren(profile, facts, button('Connections', 'outline-button', showConnections));
}

function activityRow(item, key) {
  const row = element(item.detail ? 'details' : 'div', 'activity-row');
  const caption = element(item.detail ? 'summary' : 'div', item.detail ? '' : 'activity-label', item.label);
  if (item.status) {
    const status = element('span', 'activity-status', item.status === 'waiting' ? 'Needs you' : item.status);
    status.dataset.status = item.status;
    caption.append(status);
  }
  row.append(caption);
  if (item.detail) {
    row.open = openedActivity.has(key);
    row.addEventListener('toggle', () => {
      if (row.open) openedActivity.add(key);
      else openedActivity.delete(key);
    });
    row.append(element('p', '', item.detail));
  }
  return row;
}

function activityStack(message) {
  const stack = element('div', 'activity-stack');
  const settled = message.activity.filter(item => item.status !== 'running');
  const active = message.activity.filter(item => item.status === 'running');
  const rows = (items) => items.map(item => activityRow(item, message.id + item.label));
  if (message.activity.length > 3 && settled.length >= 2) {
    const group = element('details', 'activity-row');
    group.open = openedActivity.has(message.id);
    group.addEventListener('toggle', () => {
      if (group.open) openedActivity.add(message.id);
      else openedActivity.delete(message.id);
    });
    const failed = settled.filter(item => item.status === 'failed').length;
    const caption = element('summary', '', settled.length + ' actions');
    if (failed) {
      const status = element('span', 'activity-status', failed + ' failed');
      status.dataset.status = 'failed';
      caption.append(status);
    }
    group.append(caption, ...rows(settled));
    stack.append(group, ...rows(active));
  } else {
    stack.append(...rows(message.activity));
  }
  return stack;
}

function latest() {
  const scroll = $('message-scroll');
  scroll.scrollTop = scroll.scrollHeight;
  $('jump-latest').hidden = true;
}

function nearBottom() {
  const scroll = $('message-scroll');
  return scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 90;
}

function renderMessages(forceScroll = false) {
  const id = state.agent;
  const agent = AGENTS[id];
  const messages = messagesFor(id);
  const signature = JSON.stringify([id, state.demo, messages, statusOf(id)]);
  if (signature === threadSignature) {
    if (forceScroll) latest();
    return;
  }
  const thread = id + ':' + state.demo;
  const sameThread = thread === displayedThread;
  const wasNear = nearBottom();
  displayedThread = thread;
  threadSignature = signature;
  $('thread-intro').hidden = !state.demo;
  if (state.demo) {
    $('thread-intro').replaceChildren(avatar(id), element('h2', '', agent.title), element('p', '', 'Conversation with ' + agent.name));
  }
  const nodes = [];
  let lastDay = '';
  for (const message of messages) {
    const date = message.timestamp && new Date(message.timestamp);
    const valid = date && Number.isFinite(date.valueOf());
    const label = valid ? (date.toDateString() === new Date().toDateString() ? 'Today' : day.format(date)) : '';
    if (label && label !== lastDay) nodes.push(element('div', 'line-date', label));
    lastDay = label || lastDay;
    if (message.activity) {
      nodes.push(activityStack(message));
      continue;
    }
    const row = element('article', 'message' + (message.self ? ' self' : ''));
    const body = element('div', 'message-body');
    const meta = element('div', 'message-meta', message.self ? 'You' : agent.name);
    if (valid) {
      const stamp = element('time', '', time.format(date));
      stamp.dateTime = date.toISOString();
      meta.append(stamp);
    }
    body.append(meta, element('p', 'message-text', message.text));
    if (!message.self) row.append(avatar(id));
    row.append(body);
    nodes.push(row);
  }
  if (!nodes.length) nodes.push(element('p', 'empty', statusOf(id).detail || 'New messages will appear here.'));
  $('messages').replaceChildren(...nodes);
  if (forceScroll || (sameThread && wasNear)) latest();
  else if (sameThread && messages.length) $('jump-latest').hidden = false;
  else $('message-scroll').scrollTop = 0;
}

function sizeDraft() {
  const draft = $('draft');
  const composer = $('composer');
  const hadMultiline = composer.hasAttribute('data-multiline');
  composer.removeAttribute('data-multiline');
  draft.style.height = '28px';
  const multiline = draft.scrollHeight > 29;
  composer.toggleAttribute('data-multiline', multiline);
  draft.style.height = Math.min(124, Math.max(28, draft.scrollHeight)) + 'px';
  if (multiline !== hadMultiline && nearBottom()) latest();
}

function renderWaiting() {
  clearTimeout(waitingTimer);
  const pending = state.pending[state.agent];
  const hide = !pending || (workspace.dataset.pane === 'list' && matchMedia('(max-width: 655px)').matches);
  if (hide) {
    $('waiting').hidden = true;
    orb.set('');
    return;
  }
  const elapsed = Date.now() - pending.started;
  const waiting = pending.state === 'accepted';
  const label = waiting ? 'Waiting for reply' : pending.state === 'queued' ? 'Queued' : 'Sending…';
  const follow = nearBottom();
  $('waiting').hidden = false;
  if ($('waiting-label').textContent !== label) $('waiting-label').textContent = label;
  orb.set(waiting ? waitMotion(pending.id, elapsed) : '');
  if (follow) latest();
  if (waiting) {
    const next = [700, 12000, 35000].find(limit => elapsed < limit);
    if (next) waitingTimer = setTimeout(renderWaiting, next - elapsed + 20);
  }
}

function renderComposer(resize = false) {
  const id = state.agent;
  const ready = statusOf(id).ready;
  const pending = state.pending[id];
  // One mic button: Grok Bot calls go through grok_voice.js, Dot calls through dot_voice.js.
  const isDot = /^dot(?:-[a-f0-9]{24})?$/.test(id);
  const caller = isDot ? globalThis.dotVoice : id === 'grok' ? globalThis.grokVoice : null;
  const callee = isDot ? 'ChatGPT Dot' : 'Grok Bot';
  const voice = caller ? caller.statusFor(id) : {status: 'idle', error: ''};
  const voiceButton = $('voice');
  const canVoice = Boolean(!state.demo && ready && caller && navigator.mediaDevices?.getUserMedia
    && (isDot ? state.statuses[id]?.dotVoice && 'RTCPeerConnection' in window : 'AudioWorkletNode' in window));
  voiceButton.hidden = !canVoice;
  voiceButton.disabled = voice.status === 'connecting' || voice.status === 'ending';
  voiceButton.dataset.state = voice.status;
  voiceButton.setAttribute('aria-label', voice.status === 'idle' || voice.status === 'error'
    ? 'Start voice call with ' + callee : 'End voice call with ' + callee);
  voiceButton.title = voice.status === 'idle' || voice.status === 'error'
    ? 'Talk to ' + callee : voice.status === 'connecting' ? 'Connecting to ' + callee + '…' : 'End voice call';
  $('composer').toggleAttribute('data-voice', canVoice);
  $('draft').placeholder = ready ? 'Message ' + AGENTS[id].name + '…' : 'Connect ' + AGENTS[id].name + ' to send…';
  $('send').disabled = !ready || !$('draft').value.trim() || Boolean(pending && (state.demo || pending.state === 'sending'));
  $('composer-mode').textContent = voice.status === 'error' ? voice.error
    : voice.status === 'connecting' ? 'Connecting to ' + (isDot ? 'ChatGPT Dot' : 'Grok') + ' voice…'
      : voice.status === 'listening' ? 'Listening · tap the mic to end'
        : voice.status === 'speaking' ? (isDot ? 'ChatGPT Dot' : 'Grok') + ' is speaking · tap the mic to end'
          : state.demo ? 'Preview · sample replies' : ready ? '⌘↵ to send' : statusOf(id).label;
  $('notice').textContent = state.alerts[id] || '';
  if (resize) sizeDraft();
  renderWaiting();
}

function render({scroll = false, resize = false} = {}) {
  const agent = AGENTS[state.agent];
  $('head-icon').dataset.agent = state.agent;
  $('head-icon').textContent = agent.mark;
  $('agent-name').textContent = agent.name;
  $('agent-transport').textContent = agent.transport + (state.demo ? '' : ' · ' + statusOf(state.agent).label);
  renderSidebar();
  renderDetails();
  renderMessages(scroll);
  renderComposer(resize);
}

function choose(id) {
  if (!Object.hasOwn(AGENTS, id)) return;
  const changed = state.agent !== id;
  if (changed) void globalThis.grokVoice?.stopIfOtherAgent(id);
  if (changed && /^dot(?:-[a-f0-9]{24})?$/.test(state.agent)) void globalThis.dotVoice?.stop();
  drafts()[state.agent] = $('draft').value;
  state.agent = id;
  state.unread[id] = false;
  workspace.dataset.pane = 'chat';
  $('draft').value = drafts()[id] || '';
  if (changed || location.hash !== '#' + id) history.replaceState(null, '', '#' + id);
  savePreview();
  render({scroll: changed, resize: true});
  refresh();
}

function setDetails(open) {
  $('details').hidden = !open;
  $('details-button').setAttribute('aria-expanded', String(open));
}

async function api(path, body) {
  const options = body === undefined ? {} : {
    method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body),
  };
  const response = await fetch(path, options);
  const data = await response.json();
  if (!response.ok) throw new Error(data.error || 'The connector request failed.');
  return data;
}

async function refresh() {
  if (refreshBusy || !state.server || state.demo || document.hidden) return;
  refreshBusy = true;
  const id = state.agent;
  try {
    const snapshot = await api('/api/status');
    state.statuses = snapshot.statuses;
    state.beeper = snapshot.beeper;
    if (statusOf(id).ready) {
      const initial = state.live[id];
      const rows = await api('/api/messages/' + id);
      state.live[id] = rows;
      const pending = state.pending[id];
      const receivedNew = pending && pending.state !== 'sending'
        && rows.some(message => !message.self && !pending.known.has(message.id));
      if (receivedNew) {
        delete state.pending[id];
        if (state.agent !== id) state.unread[id] = true;
      }
      if (!initial) delete state.alerts[id];
    }
    render();
  } catch (error) {
    state.alerts[id] = error.message;
    if (id === state.agent) renderComposer();
  } finally {
    refreshBusy = false;
    if (state.agent !== id) refresh();
  }
}

function modal(title, subtitle) {
  $('connections-heading').textContent = title;
  $('connection-context').textContent = subtitle;
  if (!$('connections').open) $('connections').showModal();
  return $('connection-options');
}

function closeConnections() {
  $('connections').close();
  state.setup = null;
}

function showConnections() {
  state.setup = null;
  const body = modal('Connect your agents', state.demo ? 'Preview setup' : 'On this Mac');
  const lede = element('p', 'connection-lede', state.demo
    ? 'Try the setup with sample accounts. Start with any conversation.'
    : 'Use your existing agent accounts. Choose a connection to get started.');
  const rows = Object.entries(PROVIDERS).map(([id, provider]) => {
    const row = element('section', 'connection-option');
    const badge = element('span', 'avatar', provider.icon);
    badge.setAttribute('aria-hidden', 'true');
    const copy = element('div');
    const ready = provider.agents.every(agent => state.demo ? state.linked.includes(agent) : statusOf(agent).ready);
    copy.append(element('h3', '', provider.name), element('p', '', provider.sub + (ready ? ' · Ready' : '')));
    row.append(badge, copy, button(ready ? 'Open' : 'Connect', 'outline-button', () => {
      if (ready) {
        closeConnections();
        choose(provider.agents[0]);
      } else if (state.demo) {
        state.setup = {id, stage: 0, targets: []};
        renderSetup();
      } else showLiveSetup(id);
    }));
    return row;
  });
  const actions = element('div', 'connection-actions');
  actions.append(button('Open inbox', 'primary-button', closeConnections));
  if (state.server) actions.append(button(state.demo ? 'Use live inbox' : 'Try sample inbox', 'text-button', switchMode));
  if (!state.demo && state.beeper === 'connected') {
    actions.append(button('Disconnect Beeper Desktop', 'text-button', async () => {
      try {
        await api('/api/disconnect/beeper', {});
        for (const id of ['instinct', 'fo', 'dot']) {
          delete state.live[id];
          delete state.statuses[id];
          delete state.pending[id];
        }
        state.beeper = 'unauthorized';
        render();
        showConnections();
        refresh();
      } catch (error) {
        actions.append(element('p', 'notice', error.message));
      }
    }));
  }
  body.replaceChildren(lede, ...rows, actions);
}

function switchMode() {
  drafts()[state.agent] = $('draft').value;
  state.demo = !state.demo;
  state.pending = {};
  $('draft').value = drafts()[state.agent] || '';
  showConnections();
  render({resize: true});
  refresh();
}

function renderSetup() {
  const setup = state.setup;
  const provider = PROVIDERS[setup.id];
  const titles = [provider.prompt, provider.choose, 'You’re ready to chat'];
  const body = modal(titles[setup.stage], 'Preview setup · ' + provider.name);
  const progress = element('div', 'setup-progress');
  progress.setAttribute('aria-label', 'Setup step ' + (setup.stage + 1) + ' of 3');
  for (let index = 0; index < 3; index++) {
    const segment = element('span');
    segment.dataset.reached = String(index <= setup.stage);
    progress.append(segment);
  }
  const content = element('div', 'wizard-body');
  const actions = element('div', 'connection-actions');
  if (setup.stage === 0) {
    content.append(element('p', '', provider.hint));
    const label = setup.id === 'imessage' ? 'Check Messages access' : 'Check sign-in';
    actions.append(button(label, 'primary-button', () => { setup.stage = 1; renderSetup(); }));
  } else if (setup.stage === 1) {
    content.append(element('p', '', provider.agents.length > 1 ? 'Select the chats you want to start with.' : 'Confirm this sample conversation.'));
    const confirm = button('Confirm ' + (provider.agents.length > 1 ? 'chats' : 'chat'), 'primary-button', () => {
      state.linked = Array.from(new Set([...state.linked, ...setup.targets]));
      savePreview();
      setup.stage = 2;
      renderSetup();
    });
    if (!setup.targets.length) setup.targets = [...provider.agents];
    for (const id of provider.agents) {
      const checkbox = element('input');
      checkbox.type = 'checkbox';
      checkbox.checked = setup.targets.includes(id);
      checkbox.onchange = () => {
        setup.targets = provider.agents.filter(agent => content.querySelector('[data-target="' + agent + '"]').checked);
        confirm.disabled = !setup.targets.length;
      };
      checkbox.dataset.target = id;
      const label = element('label');
      label.append(checkbox, document.createTextNode(AGENTS[id].name));
      content.append(label);
    }
    actions.append(confirm);
  } else {
    content.append(element('strong', '', setup.targets.map(id => AGENTS[id].name).join(' and ')),
      element('p', '', 'Open the conversation now. You can connect more agents whenever you like.'));
    actions.append(button('Open chat', 'primary-button', () => {
      closeConnections();
      choose(setup.targets[0]);
    }));
  }
  actions.append(button(setup.stage === 0 ? 'Back to connections' : 'Back', 'text-button', () => {
    if (setup.stage === 0) showConnections();
    else { setup.stage -= 1; renderSetup(); }
  }));
  body.replaceChildren(progress, content, actions);
  actions.querySelector('.primary-button')?.focus();
}

function showLiveSetup(id) {
  const provider = PROVIDERS[id];
  const body = modal(provider.name, 'Existing local connector');
  const content = element('div', 'wizard-body');
  for (const agent of provider.agents) {
    content.append(element('strong', '', AGENTS[agent].name), element('p', '', statusOf(agent).detail || statusOf(agent).label));
  }
  const actions = element('div', 'connection-actions');
  if (id === 'grok') {
    content.append(element('p', '', 'Use the local Nuncio sign-in for this pilot.'));
    actions.append(button('Check connection', 'primary-button', async () => { await refresh(); showLiveSetup(id); }));
  } else if (state.beeper !== 'connected') {
    const authorize = element('a', 'primary-button', 'Authorize Beeper Desktop');
    authorize.href = '/connect/beeper';
    authorize.target = '_blank';
    authorize.rel = 'noopener';
    actions.append(authorize);
  } else if (id === 'imessage') {
    const form = element('form', 'contact-form');
    const input = element('input');
    input.placeholder = 'Fo’s iMessage number or email';
    input.setAttribute('aria-label', input.placeholder);
    input.required = true;
    input.oninput = () => input.setCustomValidity('');
    const submit = element('button', 'primary-button', 'Find Fo chat');
    submit.type = 'submit';
    form.append(input, submit);
    form.onsubmit = async event => {
      event.preventDefault();
      submit.disabled = true;
      try {
        await api('/api/target/fo', {contact: input.value.trim()});
        closeConnections();
        choose('fo');
      } catch (error) {
        input.setCustomValidity(error.message);
        input.reportValidity();
      } finally { submit.disabled = false; }
    };
    content.append(form);
  }
  actions.append(button('Back to connections', 'text-button', showConnections));
  body.replaceChildren(content, actions);
}

async function sendCurrent(event) {
  event.preventDefault();
  const id = state.agent;
  const text = $('draft').value.trim();
  if (!text || $('send').disabled) return;
  const pending = {id: idFor(), started: Date.now(), state: state.demo ? 'accepted' : 'sending',
    known: new Set(messagesFor(id).filter(message => !message.self).map(message => message.id))};
  state.pending[id] = pending;
  delete state.alerts[id];
  if (state.demo) {
    state.sample[id].push({id: pending.id, self: true, timestamp: now(), text});
    $('draft').value = drafts()[id] = '';
    savePreview();
    render({scroll: true, resize: true});
    setTimeout(() => {
      state.sample[id].push({id: idFor(), self: false, timestamp: now(), text: AGENTS[id].answer});
      if (state.pending[id] === pending) delete state.pending[id];
      if (state.agent !== id || workspace.dataset.pane === 'list' && matchMedia('(max-width: 655px)').matches) state.unread[id] = true;
      savePreview();
      if (state.demo) render();
    }, AGENTS[id].wait);
    return;
  }
  renderComposer();
  try {
    const receipt = await api('/api/messages/' + id, {text});
    if (state.pending[id] !== pending) return;
    pending.state = receipt.queued ? 'queued' : 'accepted';
    pending.started = Date.now();
    if (drafts()[id]?.trim() === text) drafts()[id] = '';
    if (state.agent === id && $('draft').value.trim() === text) $('draft').value = '';
    renderComposer(true);
    refresh();
  } catch (error) {
    if (state.pending[id] === pending) delete state.pending[id];
    state.alerts[id] = error.message;
    if (state.agent === id && !state.demo) renderComposer();
  }
}

$('search').addEventListener('input', renderSidebar);
$('draft').addEventListener('input', () => {
  drafts()[state.agent] = $('draft').value;
  savePreview();
  renderComposer(true);
});
$('draft').addEventListener('keydown', event => {
  if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && !event.isComposing) {
    event.preventDefault();
    $('composer').requestSubmit();
  }
});
$('composer').addEventListener('submit', sendCurrent);
$('voice').addEventListener('click', () => {
  const caller = /^dot(?:-[a-f0-9]{24})?$/.test(state.agent) ? globalThis.dotVoice : globalThis.grokVoice;
  void caller?.toggle(state.agent).then(() => renderComposer());
});
window.addEventListener('grokvoicechange', () => renderComposer());
window.addEventListener('dotvoicechange', () => renderComposer());
$('message-scroll').addEventListener('scroll', () => { if (nearBottom()) $('jump-latest').hidden = true; });
$('jump-latest').onclick = latest;
$('details-button').onclick = () => setDetails($('details').hidden);
$('close-details').onclick = () => { setDetails(false); $('details-button').focus(); };
$('connections-button').onclick = showConnections;
$('close-connections').onclick = closeConnections;
$('connections').addEventListener('close', () => { state.setup = null; });
$('back').onclick = () => {
  workspace.dataset.pane = 'list';
  setDetails(false);
  renderWaiting();
  $('agents').querySelector('[aria-current]')?.focus();
};
$('theme').onclick = () => {
  state.theme = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
  applyTheme();
  savePreview();
};
darkPreference.addEventListener('change', applyTheme);
document.addEventListener('keydown', event => {
  if (event.key === '/' && !event.target.closest('button, input, textarea, [contenteditable]') && $('search').getClientRects().length) {
    event.preventDefault();
    $('search').focus();
  }
});
const composerObserver = new ResizeObserver(([entry]) => {
  if (entry.contentRect.width === composerWidth) return;
  composerWidth = entry.contentRect.width;
  sizeDraft();
});
composerObserver.observe($('composer'));
window.addEventListener('hashchange', () => choose(location.hash.slice(1)));
$('draft').value = drafts()[state.agent] || '';
state.unread[state.agent] = false;
applyTheme();
render({scroll: true, resize: true});
if (location.protocol !== 'file:' && new URLSearchParams(location.search).get('preview') !== '1') {
  api('/api/health').then(data => {
    if (data.service !== 'agent-hub') return;
    state.server = true;
    state.demo = false;
    $('draft').value = drafts()[state.agent] || '';
    render({resize: true});
    refresh();
    setInterval(refresh, 5000);
    window.addEventListener('focus', refresh);
  }).catch(() => {});
}
