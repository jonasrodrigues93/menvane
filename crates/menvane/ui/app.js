'use strict';


const AGENT_COLORS = { antigravity: '#4285F4', 'claude-code': '#D97757', codex: '#8FD0C4', opencode: '#7B8CFF' };
const AGENT_NAMES = { antigravity: 'Antigravity', 'claude-code': 'Claude', codex: 'Codex', opencode: 'opencode' };
const colorOf = (a) => AGENT_COLORS[a] || '#A3A39C';
const nameOf = (a) => AGENT_NAMES[a] || a;
const plural = (n, one, many) => `${nf(n)} ${Number(n) === 1 ? one : many}`;
const nf = (n) => Number(n || 0).toLocaleString('pt-BR');
const dec = (n, d = 2) => Number(n).toFixed(d).replace('.', ',');
const snippet = (s, n) => {
  const t = String(s || '').replace(/\s+/g, ' ').trim();
  return t.length > n ? `${t.slice(0, n)}…` : t;
};

function agentBadge(agent) {
  return h(
    'span',
    { class: 'pill', style: { borderColor: colorOf(agent) } },
    h('span', { class: 'agent-dot', style: { color: colorOf(agent), background: colorOf(agent) } }),
    nameOf(agent),
  );
}

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  if (props) {
    for (const [k, v] of Object.entries(props)) {
      if (v === null || v === undefined || v === false) continue;
      if (k === 'class') el.className = v;
      else if (k === 'text') el.textContent = v;
      else if (k === 'style') Object.assign(el.style, v);
      else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2).toLowerCase(), v);
      else if (k === 'value') el.value = v;
      else if (k === 'checked') el.checked = !!v;
      else el.setAttribute(k, v === true ? '' : String(v));
    }
  }
  for (const c of kids.flat()) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

async function api(path, opts = {}) {
  const r = await fetch(path, opts);
  let body = null;
  try {
    body = await r.json();
  } catch (_) {
    body = null;
  }
  if (!r.ok) {
    const err = new Error((body && body.error) || `HTTP ${r.status}`);
    if (body && body.fields) err.fields = body.fields;
    err.body = body;
    throw err;
  }
  return body;
}

const post = (path, body) =>
  api(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body || {}) });

function formatDateTime(ts) {
  if (!ts) return '—';
  return new Date(ts).toLocaleString('pt-BR', {
    day: '2-digit',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
  });
}

// ============================================================================ tema

function initTheme() {
  const urlTheme = new URLSearchParams(location.search).get('theme');
  const saved = urlTheme || localStorage.getItem('menvane-theme');
  const prefersLight = window.matchMedia && window.matchMedia('(prefers-color-scheme: light)').matches;
  const theme = saved || (prefersLight ? 'light' : 'dark');
  document.documentElement.setAttribute('data-theme', theme);
  const btn = document.getElementById('theme-btn');
  if (btn) {
    btn.onclick = () => {
      const current = document.documentElement.getAttribute('data-theme') === 'light' ? 'light' : 'dark';
      const next = current === 'light' ? 'dark' : 'light';
      document.documentElement.setAttribute('data-theme', next);
      localStorage.setItem('menvane-theme', next);
    };
  }
  if (window.matchMedia) {
    const mq = window.matchMedia('(prefers-color-scheme: light)');
    const update = (e) => {
      if (!localStorage.getItem('menvane-theme')) {
        document.documentElement.setAttribute('data-theme', e.matches ? 'light' : 'dark');
      }
    };
    if (mq.addEventListener) mq.addEventListener('change', update);
    else if (mq.addListener) mq.addListener(update);
  }
}

function formatSecs(total) {
  const t = Math.max(0, Math.round(total));
  if (t < 60) return `${t}s`;
  if (t < 3600) return `${Math.floor(t / 60)}min ${t % 60}s`;
  return `${Math.floor(t / 3600)}h ${Math.floor((t % 3600) / 60)}min`;
}

// ============================================================================ status

async function refreshStatus() {
  const box = document.getElementById('status');
  if (!box) return;
  try {
    const s = await api('/api/status');
    const c = s.counts || {};
    const lines = [
      h('div', { class: 'status-line' }, h('span', { class: 'dot on' }), 'Daemon ativo'),
      h('div', { class: 'row-between' }, h('span', { text: 'Turnos' }), h('span', { class: 'mono', text: nf(c.turns) })),
      c.pending_reviews > 0
        ? h('div', { class: 'row-between', style: { color: 'var(--amber)' } }, h('span', { text: 'Revisão pendente' }), h('span', { class: 'mono', text: nf(c.pending_reviews) }))
        : null,
      c.pipeline_jobs > 0
        ? h('div', { class: 'row-between' }, h('span', { text: 'Fila pipeline' }), h('span', { class: 'mono', text: nf(c.pipeline_jobs) }))
        : null,
    ];
    box.replaceChildren(...lines.filter(Boolean));
  } catch (_) {
    box.replaceChildren(
      h('div', { class: 'status-line' }, h('span', { class: 'dot off' }), 'Desconectado'),
    );
  }
}


// ============================================================================ Review

const EVENT_KIND_LABELS = { user_input: 'Usuário', tool_call: 'Comando', tool_output: 'Saída' };
class ReviewPage {
  constructor() {
    this.jobs = [];
    this.busy = false;
    this.el = h('div', { class: 'page' });
  }

  async mount() {
    try {
      const data = await api('/api/review');
      this.jobs = data.failed_jobs || [];
      this.render();
    } catch (error) {
      this.el.replaceChildren(h('p', { class: 'error', text: `Erro: ${error.message}` }));
    }
  }

  async act(job, action) {
    if (this.busy) return;
    this.busy = true;
    try {
      await post('/api/review/job', { turn_id: job.id, action });
      await this.mount();
    } catch (error) {
      this.el.prepend(h('div', { class: 'error-box', role: 'alert', text: `Erro: ${error.message}` }));
    } finally {
      this.busy = false;
    }
  }

  render() {
    const head = h('div', { class: 'page-head' }, h('div', null,
      h('h1', { text: 'Falhas de processamento' }),
      h('p', { class: 'sub', text: 'Jobs que precisam de uma nova tentativa ou descarte.' })));
    const list = this.jobs.length ? h('div', { class: 'candidates-list' }, ...this.jobs.map((job) => {
      const events = job.events || {};
      return h('article', { class: 'candidate-box' },
        h('div', { class: 'row-between' },
          h('span', { class: 'pill danger', text: 'Falha de processamento' }),
          h('span', { class: 'pill', text: `${job.attempts} de ${job.max_attempts} tentativas` })),
        h('div', { class: 'review-job-meta' }, agentBadge(job.agent),
          h('span', { class: 'mono', text: formatDateTime(job.started_at_ms) }),
          h('a', { class: 'ev-link', href: `#/turns/${encodeURIComponent(job.id)}`, text: 'Abrir turno' })),
        h('p', { class: 'case-text', text: job.first_request || '(sem pedido registrado)' }),
        h('p', { class: 'note', text: `${plural(events.total, 'evento', 'eventos')}: ${plural(events.user_inputs, 'pedido', 'pedidos')}, ${plural(events.commands, 'comando', 'comandos')}, ${plural(events.outputs, 'saída', 'saídas')}` }),
        h('ul', { class: 'preview-list' }, ...(job.preview || []).map((part) =>
          h('li', null, h('span', { class: 'kicker', text: EVENT_KIND_LABELS[part.kind] || part.kind }), ' ', h('span', { class: 'mono', text: part.text })))),
        h('div', { class: 'error-box', text: job.error || '(sem mensagem)' }),
        h('div', { class: 'candidate-actions' },
          h('button', { class: 'btn small', type: 'button', onClick: () => this.act(job, 'retry'), text: 'Tentar de novo' }),
          h('button', { class: 'btn small danger', type: 'button', onClick: () => this.act(job, 'discard'), text: 'Descartar' })));
    })) : h('div', { class: 'surface empty-state' }, h('p', { class: 'note', text: 'Nenhum job com falha aguardando decisão.' }));
    this.el.replaceChildren(head, list);
  }
}


class SessionsPage {
  constructor(sessionId) {
    this.sessionId = sessionId ? decodeURIComponent(sessionId) : null;
    this.sessions = [];
    this.agent = 'all';
    this.el = h('div', { class: 'page' });
  }

  async mount() {
    try {
      const params = new URLSearchParams({ agent: this.agent });
      if (this.sessionId) params.set('session_id', this.sessionId);
      this.sessions = await api(`/api/sessions?${params}`);
      this.render();
    } catch (e) {
      this.el.replaceChildren(h('p', { class: 'error', text: `Erro: ${e.message}` }));
    }
  }

  render() {
    const head = h(
      'div',
      { class: 'page-head' },
      h('div', null,
        this.sessionId ? h('a', { class: 'ev-link', href: '#/sessions', text: '← todas as sessões' }) : null,
        h('h1', { text: 'Sessões' }),
        h('p', { class: 'sub', text: 'Transcrições capturadas, agrupadas por sessão' }),
      ),
      h('div', { class: 'toolbar' },
        h('button', { class: `chip ${this.agent === 'all' ? 'active' : ''}`, text: 'Todos os agentes', onClick: () => { this.agent = 'all'; this.mount(); } }),
        ...Object.keys(AGENT_NAMES).map((a) => h('button', { class: `chip ${this.agent === a ? 'active' : ''}`, text: AGENT_NAMES[a], onClick: () => { this.agent = a; this.mount(); } })),
      ),
    );

    const list = h('div', { class: 'feed' });
    for (const session of this.sessions) {
      list.append(
        h(
          'a',
          { class: 'ep-tile', href: `#/sessions/${encodeURIComponent(session.session_id)}` },
          h('div', { class: 'row-between' },
            h('div', { style: { display: 'flex', gap: '8px', alignItems: 'center' } },
              agentBadge(session.agent),
              session.project_name ? h('span', { class: 'pill', title: session.project_id, text: session.project_name }) : null,
              h('span', { class: 'mono', style: { fontSize: '12px', color: 'var(--muted)' }, text: session.session_id }),
            ),
            h('span', { class: 'mono', style: { fontSize: '12px', color: 'var(--muted)' }, text: `Início ${formatDateTime(session.started_at_ms)}` }),
          ),
          h('div', { class: 'row-between', style: { fontSize: '12px', color: 'var(--muted)' } },
            h('span', { text: `Fim ${formatDateTime(session.ended_at_ms)}` }),
            h('span', { text: `${plural(session.turns_count, 'turno', 'turnos')} · ${plural(session.events_count, 'evento', 'eventos')} · ${session.episodes_count}/${session.turns_count} episódios` }),
          ),
        ),
      );
    }

    this.el.replaceChildren(head, list);
  }
}


const EPISODES_PAGE_SIZE = 50;
const EPISODES_DEBOUNCE_MS = 250;
const EPISODE_ROW_TITLE_CHARS = 160;
let episodesFilterMemo = null;

class EpisodesPage {
  constructor() {
    const m = episodesFilterMemo || {};
    this.f = {
      q: m.q || '',
      agents: new Set(m.agents || []),
      project: m.project || '',
      from: m.from || '',
      to: m.to || '',
      order: m.order || 'desc',
    };
    this.items = [];
    this.total = 0;
    this.projects = [];
    this.loading = false;
    this.error = null;
    this.seq = 0;
    this.timer = null;
    this.el = h('div', { class: 'page' });
    this.render();
  }

  mount() {
    this.load(false);
  }

  unmount() {
    clearTimeout(this.timer);
  }

  remember() {
    episodesFilterMemo = { ...this.f, agents: [...this.f.agents] };
  }

  changed() {
    this.remember();
    this.load(false);
  }

  query(offset) {
    const p = new URLSearchParams({
      limit: String(EPISODES_PAGE_SIZE),
      offset: String(offset),
      order: this.f.order,
      tz: String(new Date().getTimezoneOffset()),
    });
    if (this.f.q) p.set('q', this.f.q);
    if (this.f.agents.size) p.set('agent', [...this.f.agents].join(','));
    if (this.f.project) p.set('project', this.f.project);
    if (this.f.from) p.set('from', this.f.from);
    if (this.f.to) p.set('to', this.f.to);
    return p.toString();
  }

  hasFilters() {
    return Boolean(this.f.q || this.f.agents.size || this.f.project || this.f.from || this.f.to);
  }

  async load(more) {
    const seq = ++this.seq;
    const offset = more ? this.items.length : 0;
    this.loading = true;
    this.renderResults();
    try {
      const data = await api(`/api/episodes?${this.query(offset)}`);
      if (seq !== this.seq) return;
      this.items = more ? this.items.concat(data.items) : data.items;
      this.total = data.total;
      this.error = null;
      if (data.projects) {
        this.projects = data.projects;
        this.fillProjects();
      }
    } catch (e) {
      if (seq !== this.seq) return;
      this.error = e.message;
    }
    if (seq !== this.seq) return;
    this.loading = false;
    this.renderResults();
  }

  fillProjects() {
    const options = [h('option', { value: '', text: 'Todos os projetos' })];
    for (const p of this.projects) options.push(h('option', { value: p.key, text: p.name, title: p.key }));
    this.projectSelect.replaceChildren(...options);
    this.projectSelect.value = this.f.project;
  }

  render() {
    const head = h(
      'div',
      { class: 'page-head' },
      h('div', null, h('h1', { text: 'Episódios' }), h('p', { class: 'sub', text: 'O que foi extraído de cada turno. O restante está na sessão.' })),
    );

    this.search = h('input', {
      class: 'field ep-search-field',
      type: 'search',
      placeholder: 'Buscar no título, objetivo, resumo e detalhes…',
      'aria-label': 'Buscar nos episódios',
      value: this.f.q,
    });
    this.search.addEventListener('input', () => {
      clearTimeout(this.timer);
      this.timer = setTimeout(() => {
        const next = this.search.value.trim();
        if (next === this.f.q) return;
        this.f.q = next;
        this.changed();
      }, EPISODES_DEBOUNCE_MS);
    });

    this.projectSelect = h('select', {
      class: 'field',
      'aria-label': 'Projeto',
      onChange: (e) => { this.f.project = e.target.value; this.changed(); },
    });
    this.orderSelect = h('select', {
      class: 'field',
      'aria-label': 'Ordenação por data',
      onChange: (e) => { this.f.order = e.target.value; this.changed(); },
    },
    h('option', { value: 'desc', text: 'Mais recentes primeiro' }),
    h('option', { value: 'asc', text: 'Mais antigos primeiro' }));
    this.orderSelect.value = this.f.order;

    const agentBoxes = Object.keys(AGENT_NAMES).map((a) =>
      h('label', { class: 'toggle' },
        h('input', {
          type: 'checkbox',
          checked: this.f.agents.has(a),
          onChange: (e) => { toggleInSet(this.f.agents, a, e.target.checked); this.changed(); },
        }),
        h('span', { class: 'agent-dot', style: { color: colorOf(a), background: colorOf(a) } }),
        h('span', { text: nameOf(a) }),
      ),
    );

    const dateField = (label, key) =>
      h('label', { class: 'ep-field ep-field-date' },
        h('span', { class: 'kicker', text: label }),
        h('input', {
          class: 'field',
          type: 'date',
          value: this.f[key],
          onChange: (e) => { this.f[key] = e.target.value; this.changed(); },
        }),
      );

    this.summary = h('p', { class: 'ep-summary', 'aria-live': 'polite' });
    const bar = h('div', { class: 'ep-bar' },
      this.summary,
      h('label', { class: 'ep-sort' },
        h('span', { class: 'kicker', text: 'Ordenar por data' }),
        this.orderSelect,
      ),
    );
    const filters = h(
      'section',
      { class: 'ep-filters', 'aria-label': 'Filtros de episódios' },
      h('div', { class: 'ep-filter-row' },
        h('label', { class: 'ep-field ep-field-wide' },
          h('span', { class: 'kicker', text: 'Texto' }),
          this.search,
        ),
        h('label', { class: 'ep-field ep-field-project' },
          h('span', { class: 'kicker', text: 'Projeto' }),
          this.projectSelect,
        ),
        dateField('De', 'from'),
        dateField('Até', 'to'),
      ),
      h('div', { class: 'ep-filter-row' },
        h('div', { class: 'ep-filter-group' },
          h('span', { class: 'kicker', text: 'Agente' }), ...agentBoxes),
        h('button', {
          class: 'btn small',
          type: 'button',
          text: 'Limpar filtros',
          onClick: () => {
            clearTimeout(this.timer);
            this.f = { q: '', agents: new Set(), project: '', from: '', to: '', order: 'desc' };
            this.search.value = '';
            this.projectSelect.value = '';
            this.orderSelect.value = 'desc';
            this.el.querySelectorAll('.ep-filters input[type="checkbox"]').forEach((cb) => { cb.checked = false; });
            this.el.querySelectorAll('.ep-filters input[type="date"]').forEach((input) => { input.value = ''; });
            this.changed();
          },
        }),
      ),
    );

    this.results = h('div', { class: 'ep-results' });
    this.el.replaceChildren(head, filters, bar, this.results);
  }

  renderResults() {
    const children = [];
    if (this.error) {
      children.push(h('p', { class: 'error', text: `Erro: ${this.error}` }));
    }
    if (this.items.length) {
      const list = h('div', { class: 'ep-list' });
      for (const t of this.items) list.append(this.episodeRow(t));
      children.push(list);
    } else if (!this.loading && !this.error) {
      children.push(h('div', { class: 'surface', style: { textAlign: 'center', padding: '40px' } },
        h('p', { class: 'note', text: this.hasFilters() ? 'Nenhum episódio encontrado para estes filtros.' : 'Nenhum episódio extraído ainda.' })));
    }
    if (this.items.length < this.total) {
      children.push(h('button', {
        class: 'btn ep-more',
        type: 'button',
        disabled: this.loading,
        text: this.loading ? 'Carregando…' : 'Carregar mais',
        onClick: () => this.load(true),
      }));
    }
    this.summary.textContent = this.summaryText();
    this.results.replaceChildren(...children);
  }

  summaryText() {
    if (this.loading && !this.items.length) return 'Carregando…';
    if (this.error) return '';
    const count = plural(this.total, 'episódio', 'episódios');
    const scope = this.f.q ? ` para “${this.f.q}”` : '';
    const shown = this.items.length < this.total ? ` · mostrando ${nf(this.items.length)}` : '';
    return `${count}${scope}${shown}`;
  }

  episodeRow(t) {
    const title = episodeTitle(t);
    // With a real title the objective moves to the second line; otherwise it is the title and the summary follows.
    const second = t.title ? (t.objective || t.summary) : t.summary;
    return h(
      'div',
      {
        class: 'ep-row', role: 'link', tabIndex: 0,
        onClick: () => { location.hash = `#/episodes/${encodeURIComponent(t.id)}`; },
        onKeydown: (e) => {
          if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); location.hash = `#/episodes/${encodeURIComponent(t.id)}`; }
        },
      },
      h('div', { class: 'ep-row-top' },
        agentBadge(t.agent),
        t.project_name ? h('span', { class: 'pill', title: t.project_id, text: t.project_name }) : null,
        jobStateBadge(t.job_state, t.job_stage),
        h('span', { class: 'meta-i', text: plural(t.turns_count || 1, 'turno', 'turnos') }),
        h('span', { class: 'ep-row-date mono', text: formatDateTime(t.started_at_ms) }),
      ),
      title ? h('p', { class: 'ep-row-title', title, text: snippet(title, EPISODE_ROW_TITLE_CHARS) }) : null,
      second ? h('p', { class: 'ep-row-body', title: second, text: t.title ? snippet(second, EPISODE_ROW_TITLE_CHARS) : second }) : null,
      h('div', { class: 'ep-row-meta' }, h('span', { class: 'mono', text: t.id }), sessionTurnLink(t.session_id, t.id, { stop: true })),
    );
  }
}

const JOB_STAGE_LABELS = { chain: 'encadeamento', extract: 'extração', index: 'indexação' };
function jobStateBadge(state, stage) {
  if (!state) return null;
  const label = JOB_STAGE_LABELS[stage] || stage || 'processamento';
  const states = { ready: 'aguardando', running: 'processando', paused: 'pausado', review: 'em revisão', error: 'falha', skipped: 'ignorado', done: 'concluído' };
  // A finished job has no stage left to name (its stage is the terminal `done`).
  const text = state === 'done' ? states.done : `${states[state] || state}: ${label}`;
  return h('span', { class: `pill ${state === 'done' ? 'ok' : 'warm'}`, text });
}

// Link from an episode to its turn in the session (the only place that shows the raw turn).
function sessionTurnLink(sessionId, turnId, { stop = false, highlight = null, text = 'Ver na sessão' } = {}) {
  if (!sessionId || !turnId) return null;
  const query = highlight ? `?highlight=${encodeURIComponent(highlight)}` : '';
  const props = {
    class: 'ep-row-session',
    href: `#/sessions/${encodeURIComponent(sessionId)}/turns/${encodeURIComponent(turnId)}${query}`,
    text: `${text} →`,
  };
  if (stop) {
    props.onClick = (e) => e.stopPropagation();
    props.onKeydown = (e) => e.stopPropagation();
  }
  return h('a', props);
}

// Episode title shared by the list, detail and turn view.
const episodeTitle = (ep) => (ep && (ep.title || ep.objective)) || '';
// Objetivo, Resumo and the markdown body ("Detalhes"), in that order. Empty sections are left out.
function episodeSections(ep) {
  const section = (title, ...kids) => h('div', { class: 'episode-section' }, h('h4', { text: title }), ...kids);
  return [
    ep.objective ? section('Objetivo', h('p', { class: 'ep-detail-summary', text: ep.objective })) : null,
    ep.summary ? section('Resumo', h('p', { class: 'ep-detail-summary', text: ep.summary })) : null,
    ep.body ? section('Detalhes', renderEpisodeMarkdown(ep.body)) : null,
  ].filter(Boolean);
}

// ============================================================================ Episode Detail
// Shows only what the model extracted from one turn. Everything else lives in the session.

class EpisodeDetailPage {
  constructor(id) {
    this.id = id;
    this.el = h('div', { class: 'page' });
  }

  async mount() {
    try {
      this.data = await api(`/api/episodes/${encodeURIComponent(this.id)}`);
      this.render();
    } catch (e) {
      const body = e.body || {};
      if (body.has_turn) {
        // The turn exists but has no extracted episode: friendly message instead of a raw 404.
        this.el.replaceChildren(
          h('a', { href: '#/episodes', class: 'ev-link', text: '← Episódios' }),
          h('div', { class: 'surface', style: { textAlign: 'center', padding: '40px' } },
            h('p', { class: 'note', text: 'Este turno não tem episódio extraído' }),
            sessionTurnLink(body.session_id, body.id || this.id),
          ),
        );
        return;
      }
      this.el.replaceChildren(
        h('a', { href: '#/episodes', class: 'ev-link', text: '← Episódios' }),
        h('p', { class: 'error', text: `Erro: ${e.message}` }),
      );
    }
  }

  render() {
    const d = this.data;
    const ep = d.episode;
    const turnId = d.id;

    const head = h('div', { class: 'ep-head' },
      h('a', { href: '#/episodes', class: 'ev-link', text: '← Episódios' }),
      h('h1', { class: 'ep-title', text: episodeTitle(ep) || 'Episódio sem título' }),
      h('div', { class: 'ep-meta' },
        agentBadge(d.agent),
        d.project_name ? h('span', { class: 'pill', title: d.project_id, text: d.project_name }) : null,
        h('span', { class: 'meta-i', title: fullTime(d.started_at_ms), text: formatDateTime(d.started_at_ms) }),
        jobStateBadge(d.job_state, d.job_stage),
        h('span', { class: 'meta-i', text: plural(d.turns_count || 1, 'turno', 'turnos') }),
        sessionTurnLink(d.session_id, turnId),
      ),
      idChip(d.id),
    );

    this.el.replaceChildren(head, h('div', { class: 'episode-box' }, ...episodeSections(ep)));
  }
}

function toggleInSet(set, value, on) {
  if (on) set.add(value);
  else set.delete(value);
}

// ============================================================================ Turn Detail

const EP_CLAMP_LINES = 12;
const EP_OUTPUT_CHARS = 8000;
const EP_CHUNK = 100;
const STATUS_UI = {
  ok: { icon: '✓', label: 'Sucesso' },
  error: { icon: '✕', label: 'Falha' },
  unknown: { icon: '•', label: 'Sem resultado' },
};
const END_REASONS = { next_input: 'próxima entrada', session_end: 'fim da sessão', inactivity: 'inatividade' };

const hhmm = (ts) => (ts ? new Date(ts).toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit' }) : '—');
const fullTime = (ts) => (ts ? new Date(ts).toLocaleString('pt-BR') : '');
const dayKey = (ts) => new Date(ts).toDateString();
const dayLabel = (ts) => new Date(ts).toLocaleDateString('pt-BR', { weekday: 'long', day: '2-digit', month: 'long' });
const fmtSize = (n) => (n >= 1024 ? `${(n / 1024).toFixed(1).replace('.', ',')} KB` : `${n} B`);
const fmtDuration = (ms) => {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} min ${s % 60 ? `${s % 60} s` : ''}`.trim();
  return `${Math.floor(m / 60)} h ${m % 60} min`;
};
const firstLine = (s) => String(s || '').split('\n').find((l) => l.trim()) || '';
const baseName = (p) => String(p || '').replace(/\/+$/, '').split('/').pop() || p;

// Canonical id (e-7x2qpd / m-k3f9a2) with a copy button.
function idChip(id, title) {
  if (!id) return null;
  const copy = h('button', { class: 'ep-link', type: 'button', text: 'copiar' });
  copy.addEventListener('click', (e) => { e.stopPropagation(); copyText(id, copy); });
  return h('span', { class: 'ep-id' },
    h('span', { class: 'dim', text: 'ID' }),
    h('span', { class: 'mono ep-id-v', title: title || id, text: id }),
    copy,
  );
}

function mdInline(text) {
  const out = [];
  const re = /`([^`\n]+)`|\*\*((?:[^*\n]|\*(?!\*))+)\*\*|(https?:\/\/[^\s<>)\]]+)/g;
  let last = 0;
  let m;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push(text.slice(last, m.index));
    if (m[1] !== undefined) out.push(h('code', { class: 'md-inline', text: m[1] }));
    else if (m[2] !== undefined) out.push(h('strong', null, ...mdInline(m[2])));
    else out.push(h('a', { class: 'ev-link', href: m[3], target: '_blank', rel: 'noopener noreferrer', text: m[3] }));
    last = re.lastIndex;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

function renderMarkdown(text) {
  const root = h('div', { class: 'md' });
  const lines = String(text).replace(/\r\n?/g, '\n').split('\n');
  const item = /^\s*([-*+]|\d+[.)])\s+(.*)$/;
  let para = [];
  const flush = () => {
    if (para.length) root.append(h('p', null, ...mdInline(para.join('\n'))));
    para = [];
  };
  let i = 0;
  while (i < lines.length) {
    const ln = lines[i];
    if (/^\s*```/.test(ln)) {
      flush();
      const buf = [];
      i++;
      while (i < lines.length && !/^\s*```\s*$/.test(lines[i])) buf.push(lines[i++]);
      i++;
      root.append(h('pre', { class: 'md-code' }, h('code', { text: buf.join('\n') })));
      continue;
    }
    const li = item.exec(ln);
    if (li) {
      flush();
      const ordered = /\d/.test(li[1]);
      const items = [];
      let m;
      while (i < lines.length && (m = item.exec(lines[i]))) {
        items.push(h('li', null, ...mdInline(m[2])));
        i++;
      }
      root.append(h(ordered ? 'ol' : 'ul', null, ...items));
      continue;
    }
    const hd = /^#{1,6}\s+(.*)$/.exec(ln);
    if (hd) {
      flush();
      root.append(h('p', { class: 'md-h' }, h('strong', null, ...mdInline(hd[1]))));
    } else if (!ln.trim()) flush();
    else para.push(ln);
    i++;
  }
  flush();
  return root;
}

// BEGIN episode-markdown
// Safe markdown renderer for the episode body (model output derived from untrusted content).
// Builds every node with h() and text nodes only: never parsed as HTML, no anchors (links show their text).
// Supports headings #..####, paragraphs, bullet/numbered lists (nested), GitHub tables, fenced
// code, `code`, **bold** and *italic*. Anything else stays plain text; it never throws.
const EPMD_MAX_CHARS = 20000;
const EPMD_FENCE = /^\s*```/;
const EPMD_FENCE_END = /^\s*```\s*$/;
const EPMD_HEADING = /^\s{0,3}(#{1,4})\s+(.*?)(?:\s+#+)?\s*$/;
const EPMD_ITEM = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;
const EPMD_TABLE_SEP = /^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$/;

function epmdInline(text) {
  const out = [];
  let buf = '';
  const flush = () => {
    if (buf) out.push(buf);
    buf = '';
  };
  const s = String(text);
  let i = 0;
  while (i < s.length) {
    const c = s[i];
    const link = c === '[' || c === '!' ? /^!?\[([^\]\n]*)\]\(((?:[^()\n]|\([^()\n]*\))*)\)/.exec(s.slice(i, i + 600)) : null;
    if (c === '\\' && i + 1 < s.length && /[\\`*_[\]()|#>!-]/.test(s[i + 1])) {
      buf += s[i + 1];
      i += 2;
    } else if (c === '`') {
      let n = 1;
      while (s[i + n] === '`') n++;
      const fence = '`'.repeat(n);
      const end = s.indexOf(fence, i + n);
      if (end > i + n && s[end + n] !== '`') {
        flush();
        out.push(h('code', { class: 'epmd-inline' }, s.slice(i + n, end).trim() || s.slice(i + n, end)));
        i = end + n;
      } else {
        buf += fence;
        i += n;
      }
    } else if (c === '*' && s[i + 1] === '*' && s[i + 2] && !/\s/.test(s[i + 2])) {
      const end = s.indexOf('**', i + 2);
      if (end > i + 2 && !/\s/.test(s[end - 1])) {
        flush();
        out.push(h('strong', null, ...epmdInline(s.slice(i + 2, end))));
        i = end + 2;
      } else {
        buf += '**';
        i += 2;
      }
    } else if (c === '*' && s[i + 1] && !/[\s*]/.test(s[i + 1])) {
      let end = -1;
      for (let j = s.indexOf('*', i + 1); j !== -1; j = s.indexOf('*', j + 1)) {
        if (!/\s/.test(s[j - 1]) && s[j + 1] !== '*' && s[j - 1] !== '*') { end = j; break; }
      }
      if (end > i + 1) {
        flush();
        out.push(h('em', null, ...epmdInline(s.slice(i + 1, end))));
        i = end + 1;
      } else {
        buf += c;
        i++;
      }
    } else if (link) {
      // Links and images are never rendered as elements: only their text survives.
      flush();
      out.push(...epmdInline(link[1]));
      i += link[0].length;
    } else {
      buf += c;
      i++;
    }
  }
  flush();
  return out;
}

// Splits a table row on unescaped pipes outside inline code.
function epmdCells(line) {
  let s = line.trim();
  if (s.startsWith('|')) s = s.slice(1);
  const cells = [];
  let cur = '';
  let code = false;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (c === '\\' && s[i + 1] === '|') { cur += '\\|'; i++; }
    else if (c === '`') { code = !code; cur += c; }
    else if (c === '|' && !code) { cells.push(cur.trim()); cur = ''; }
    else cur += c;
  }
  if (cur.trim() || cells.length === 0) cells.push(cur.trim());
  return cells;
}

function epmdIsTableStart(lines, i) {
  if (i + 1 >= lines.length || !lines[i].includes('|') || !EPMD_TABLE_SEP.test(lines[i + 1])) return false;
  return epmdCells(lines[i]).length === epmdCells(lines[i + 1]).length;
}

function epmdTable(lines, start) {
  const head = epmdCells(lines[start]);
  const align = epmdCells(lines[start + 1]).map((c) => {
    if (c.startsWith(':') && c.endsWith(':')) return 'center';
    return c.endsWith(':') ? 'right' : null;
  });
  const cell = (tag, text, k) => h(tag, { style: align[k] ? { textAlign: align[k] } : null }, ...epmdInline(text));
  const rows = [];
  let i = start + 2;
  while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
    const cells = epmdCells(lines[i]);
    rows.push(h('tr', null, ...head.map((_, k) => cell('td', cells[k] || '', k))));
    i++;
  }
  const table = h('table', { class: 'epmd-table' },
    h('thead', null, h('tr', null, ...head.map((t, k) => cell('th', t, k)))),
    h('tbody', null, ...rows),
  );
  return [h('div', { class: 'epmd-scroll', tabindex: '0' }, table), i];
}

function epmdList(lines, start, depth) {
  const first = EPMD_ITEM.exec(lines[start]);
  const base = first[1].length;
  const ordered = /\d/.test(first[2]);
  const items = [];
  const texts = [];
  const nested = [];
  let i = start;
  while (i < lines.length) {
    const ln = lines[i];
    if (!ln.trim()) {
      let j = i;
      while (j < lines.length && !lines[j].trim()) j++;
      const next = j < lines.length ? EPMD_ITEM.exec(lines[j]) : null;
      if (next && next[1].length >= base && (i === start || items.length)) { i = j; continue; }
      break;
    }
    const m = EPMD_ITEM.exec(ln);
    if (m) {
      const indent = m[1].length;
      if (indent > base && depth < 2 && items.length) {
        const [sub, next] = epmdList(lines, i, depth + 1);
        (nested[items.length - 1] ||= []).push(sub);
        i = next;
        continue;
      }
      if (indent < base || (indent <= base && /\d/.test(m[2]) !== ordered && items.length)) break;
      items.push(true);
      texts.push(m[3]);
    } else if (EPMD_FENCE.test(ln) || EPMD_HEADING.test(ln) || epmdIsTableStart(lines, i)) {
      break;
    } else if (items.length) {
      texts[items.length - 1] += ` ${ln.trim()}`;
    } else {
      break;
    }
    i++;
  }
  const lis = texts.map((t, k) => h('li', null, ...epmdInline(t), ...(nested[k] || [])));
  return [h(ordered ? 'ol' : 'ul', { class: 'epmd-list' }, ...lis), Math.max(i, start + 1)];
}

function epmdBlocks(text) {
  const lines = String(text).replace(/\r\n?/g, '\n').split('\n');
  const blocks = [];
  let para = [];
  const flush = () => {
    if (para.length) blocks.push(h('p', null, ...epmdInline(para.join(' '))));
    para = [];
  };
  let i = 0;
  while (i < lines.length) {
    const ln = lines[i];
    if (EPMD_FENCE.test(ln)) {
      flush();
      const code = [];
      i++;
      while (i < lines.length && !EPMD_FENCE_END.test(lines[i])) code.push(lines[i++]);
      i++;
      blocks.push(h('pre', { class: 'epmd-code', tabindex: '0' }, h('code', null, code.join('\n'))));
      continue;
    }
    const hd = EPMD_HEADING.exec(ln);
    if (hd) {
      flush();
      const tag = ['h3', 'h4', 'h5', 'h5'][hd[1].length - 1];
      blocks.push(h(tag, { class: 'epmd-h' }, ...epmdInline(hd[2])));
      i++;
      continue;
    }
    if (epmdIsTableStart(lines, i)) {
      flush();
      const [node, next] = epmdTable(lines, i);
      blocks.push(node);
      i = next;
      continue;
    }
    if (EPMD_ITEM.test(ln)) {
      flush();
      const [node, next] = epmdList(lines, i, 0);
      blocks.push(node);
      i = next;
      continue;
    }
    if (!ln.trim()) flush();
    else para.push(ln.trim());
    i++;
  }
  flush();
  return blocks;
}

function renderEpisodeMarkdown(text) {
  let source = typeof text === 'string' ? text : '';
  if (source.length > EPMD_MAX_CHARS) source = `${source.slice(0, EPMD_MAX_CHARS)}…`;
  try {
    return h('div', { class: 'epmd' }, ...epmdBlocks(source));
  } catch (_) {
    return h('div', { class: 'epmd' }, h('p', null, source));
  }
}
// END episode-markdown

// ---- tool arguments
function splitCall(content) {
  const s = String(content || '');
  const m = /^(\S+)\s*([\s\S]*)$/.exec(s);
  return m ? { name: m[1], raw: m[2] } : { name: '', raw: '' };
}

function parseArgs(raw) {
  const t = String(raw || '').trim();
  if (!t.startsWith('{')) return null;
  try {
    const v = JSON.parse(t);
    return v && typeof v === 'object' && !Array.isArray(v) ? v : null;
  } catch (_) {
    return null; // JSON truncado pelo leitor (termina em "…")
  }
}

// Extracts a string from possibly truncated JSON.
function peek(raw, key) {
  const m = new RegExp(`"${key}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)`).exec(raw);
  if (!m) return null;
  try {
    return JSON.parse(`"${m[1].replace(/\\$/, '')}"`);
  } catch (_) {
    return m[1].replace(/\\n/g, '\n');
  }
}

function pickStr(args, raw, keys) {
  for (const k of keys) {
    if (args) {
      if (typeof args[k] === 'string' && args[k]) return args[k];
    } else {
      const v = peek(raw, k);
      if (v) return v;
    }
  }
  return null;
}

function briefValue(v) {
  if (typeof v === 'string') {
    if (v.length > 200) return `"…(${fmtSize(v.length)})"`;
    return JSON.stringify(v.length > 40 ? `${v.slice(0, 40)}…` : v);
  }
  if (v && typeof v === 'object') return Array.isArray(v) ? `[${v.length}]` : '{…}';
  return String(v);
}

function summarizeCall(name, raw) {
  const n = name.toLowerCase();
  const args = parseArgs(raw);
  const cmd = pickStr(args, raw, ['command', 'cmd']);
  if (cmd) return firstLine(cmd);
  if (['agent', 'task', 'sendmessage', 'spawn_agent', 'send_input'].includes(n)) {
    const s = pickStr(args, raw, ['description', 'summary', 'message', 'content', 'prompt']);
    if (s) return snippet(s, 140);
  }
  const pattern = pickStr(args, raw, ['pattern', 'regex', 'Query', 'SearchPattern']);
  if (pattern) {
    const where = pickStr(args, raw, ['path', 'glob', 'SearchPath']);
    return where ? `${pattern}  em ${baseName(where)}` : pattern;
  }
  const path = pickStr(args, raw, ['file_path', 'path', 'filePath', 'AbsolutePath', 'notebook_path', 'TargetFile', 'file']);
  if (path) {
    let hint = '';
    if (args) {
      if (typeof args.content === 'string') hint = `  · ${fmtSize(args.content.length)}`;
      else if (Array.isArray(args.edits)) hint = `  · ${args.edits.length} edições`;
      else if (typeof args.old_string === 'string') hint = '  · edição';
      else if (args.offset || args.limit) hint = `  · linhas ${args.offset || 1}+${args.limit || ''}`;
    }
    return `${path}${hint}`;
  }
  const other = pickStr(args, raw, ['query', 'url', 'description', 'prompt', 'q']);
  if (other) return snippet(other, 140);
  if (args) {
    const body = Object.entries(args).slice(0, 4).map(([k, v]) => `${k}: ${briefValue(v)}`).join(', ');
    return `{ ${snippet(body, 110)} }`;
  }
  return snippet(firstLine(raw), 140);
}

function argsView(raw) {
  const args = parseArgs(raw);
  if (!args) return h('pre', { class: 'ep-pre' }, raw || '(sem argumentos)');
  const box = h('div', { class: 'ep-args' });
  for (const [k, v] of Object.entries(args)) {
    const full = typeof v === 'string' ? v : JSON.stringify(v, null, 2);
    const row = h('div', { class: 'ep-arg' }, h('span', { class: 'ep-arg-k', text: k }));
    if (full.length <= 200 && !full.includes('\n')) {
      row.append(h('span', { class: 'ep-arg-v', text: full }));
    } else {
      const val = h('span', { class: 'ep-arg-v dim', text: `…(${fmtSize(full.length)})  ${snippet(full, 80)}` });
      const more = h('button', { class: 'ep-link', type: 'button', text: 'ver tudo' });
      let shown = false;
      more.addEventListener('click', () => {
        shown = !shown;
        if (shown) {
          val.replaceWith(h('pre', { class: 'ep-pre ep-full', text: full }));
          more.textContent = 'ocultar';
          row.querySelector('.ep-full').after(more);
        } else {
          row.querySelector('.ep-full').replaceWith(val);
          more.textContent = 'ver tudo';
          val.after(more);
        }
      });
      row.append(val, more);
    }
    box.append(row);
  }
  return box;
}

function outputView(text, ui) {
  const pre = h('pre', { class: 'ep-pre ep-out' });
  let shown = Math.min(text.length, EP_OUTPUT_CHARS);
  pre.textContent = text.slice(0, shown);
  const bar = h('div', { class: 'ep-actions' });
  const copy = h('button', { class: 'ep-link', type: 'button', text: 'copiar' });
  copy.addEventListener('click', () => copyText(text, copy));
  bar.append(copy, h('span', { class: 'dim', text: `${plural(text.split('\n').length, 'linha', 'linhas')} · ${fmtSize(text.length)}` }));
  const showAll = () => {
    shown = text.length;
    pre.textContent = text;
    if (more) more.remove();
  };
  let more = null;
  if (text.length > shown) {
    more = h('button', { class: 'ep-link', type: 'button', text: `mostrar mais (+${fmtSize(text.length - shown)})`, onClick: showAll });
    bar.append(more);
  }
  ui.showAll = showAll;
  return [bar, pre];
}

class Fold {
  constructor({ cls, head, build, nav = true }) {
    this.build = build;
    this.built = false;
    this.isOpen = false;
    this.headEl = h('button', { class: 'fold-head', type: 'button', 'aria-expanded': 'false', 'data-nav': nav ? '1' : null }, head);
    this.body = h('div', { class: 'fold-body' });
    this.body.hidden = true;
    this.el = h('div', { class: `fold ${cls || ''}` }, this.headEl, this.body);
    this.headEl.addEventListener('click', () => this.open(!this.isOpen));
  }

  open(v = true) {
    if (v && !this.built) {
      this.built = true;
      this.body.append(...[].concat(this.build()).filter(Boolean));
    }
    this.isOpen = v;
    this.el.classList.toggle('open', v);
    this.headEl.setAttribute('aria-expanded', String(v));
    this.body.hidden = !v;
  }
}

function statusDot(status) {
  const s = STATUS_UI[status] || STATUS_UI.unknown;
  return h('span', { class: `st ${status}`, role: 'img', 'aria-label': s.label, title: s.label, text: s.icon });
}

function markIn(root, q) {
  const needle = q.toLowerCase();
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes = [];
  for (let n = walker.nextNode(); n; n = walker.nextNode()) nodes.push(n);
  let count = 0;
  for (const node of nodes) {
    let text = node.nodeValue;
    let idx = text.toLowerCase().indexOf(needle);
    if (idx < 0 || count > 200) continue;
    const frag = document.createDocumentFragment();
    while (idx >= 0 && count <= 200) {
      frag.append(text.slice(0, idx), h('mark', { class: 'ep-hit', text: text.slice(idx, idx + q.length) }));
      text = text.slice(idx + q.length);
      idx = text.toLowerCase().indexOf(needle);
      count++;
    }
    frag.append(text);
    node.replaceWith(frag);
  }
}

function clearMarks(root) {
  root.querySelectorAll('mark.ep-hit').forEach((m) => m.replaceWith(document.createTextNode(m.textContent)));
  root.normalize();
}

class SessionDetailPage {
  constructor(sessionId, turnId = null) {
    this.sessionId = sessionId ? decodeURIComponent(sessionId) : null;
    this.turnId = turnId;
    this.highlight = new URLSearchParams(location.hash.split('?')[1] || '').get('highlight');
    this.data = null;
    this.el = h('div', { class: 'page' });
    this.reg = new Map(); // source_key -> âncora
    this.anchors = [];
    this.filters = { messages: true, tools: true, reasoning: true, failures: false };
    this.matches = [];
    this.matchIdx = -1;
    this.query = '';
    this.onKey = (e) => this.handleKey(e);
  }

  unmount() {
    document.removeEventListener('keydown', this.onKey);
  }

  async mount() {
    try {
      if (!this.sessionId) {
        const legacy = await api(`/api/turns/${encodeURIComponent(this.turnId)}`);
        this.sessionId = legacy.turn.session_id;
        const query = location.hash.includes('?') ? `?${location.hash.split('?')[1]}` : '';
        const hash = `#/sessions/${encodeURIComponent(this.sessionId)}/turns/${encodeURIComponent(this.turnId)}${query}`;
        history.replaceState(null, '', hash);
        lastHash = location.hash;
      }
      this.data = await api(`/api/sessions/${encodeURIComponent(this.sessionId)}`);
      this.prepare();
      this.render();
      document.addEventListener('keydown', this.onKey);
      if (this.turnId) setTimeout(() => this.revealTurn(this.turnId), 100);
      if (this.highlight) setTimeout(() => this.reveal(this.highlight), 120);
    } catch (e) {
      this.el.replaceChildren(h('p', { class: 'error', text: `Erro: ${e.message}` }));
    }
  }

  prepare() {
    const { session, turns, events } = this.data;
    this.byKey = new Map(events.map((e) => [e.source_key, e]));
    this.stats = { messages: 0, tools: 0, failures: 0 };
    this.blocks = [];
    this.turnBlocks = new Map();
    const eventsByTurn = new Map();
    for (const event of events) {
      if (!eventsByTurn.has(event.turn_id)) eventsByTurn.set(event.turn_id, []);
      if (event.kind !== 'session_end') eventsByTurn.get(event.turn_id).push(event);
    }
    for (const turn of turns) {
      const own = eventsByTurn.get(turn.id) || [];
      const separator = { t: 'turn', turn, ts: turn.started_at_ms };
      this.turnBlocks.set(turn.id, this.blocks.length);
      this.blocks.push(separator);
      this.prepareTurn(own, session.id);
    }
    this.blocks.forEach((b, i) => { b.idx = i; this.link(b, [], i); });
    this.stats.tools = this.blocks.reduce((a, b) => a + (b.c ? b.c.tools : 0), 0);
    this.stats.failures = this.blocks.reduce((a, b) => a + (b.c ? b.c.fail : 0), 0);
  }

  prepareTurn(own, sessionId) {
    const runs = [];
    for (const ev of own) {
      const sub = ev.session_id !== sessionId;
      const last = runs[runs.length - 1];
      if (last && last.sub === sub && (!sub || last.session === ev.session_id)) last.events.push(ev);
      else runs.push({ sub, session: ev.session_id, events: [ev] });
    }
    this.lastAgentPrompts = [];
    for (const run of runs) {
      if (!run.sub) this.blocks.push(...this.buildBlocks(run.events, run.events));
      else {
        const inner = this.buildBlocks(run.events.filter((e) => e.kind !== 'subagent_start'), run.events);
        const first = run.events.find((e) => e.kind === 'user_input');
        let prompt = first ? first.content : null;
        if (!prompt && this.lastAgentPrompts.length) prompt = this.lastAgentPrompts.shift();
        const node = { t: 'sub', session: run.session, blocks: inner, prompt, ts: run.events[0].occurred_at_ms, c: this.count(inner) };
        this.blocks.push(node);
      }
    }
  }

  buildBlocks(evs) {
    const out = [];
    let group = null;
    let pending = [];
    const flush = () => {
      if (group) out.push(group);
      group = null;
      for (const r of pending) out.push({ t: 'reasoning', ev: r });
      pending = [];
    };
    for (const ev of evs) {
      if (ev.kind === 'tool_output' && ev.paired) continue;
      if (ev.kind === 'tool_call' || ev.kind === 'tool_output') {
        const isCall = ev.kind === 'tool_call';
        const outEv = isCall && ev.output_source_key ? this.byKey.get(ev.output_source_key) : isCall ? null : ev;
        const { name, raw } = isCall ? splitCall(ev.content) : { name: 'Saída', raw: '' };
        if (isCall && ['agent', 'task'].includes(name.toLowerCase())) {
          const p = pickStr(parseArgs(raw), raw, ['prompt', 'description']);
          if (p) this.lastAgentPrompts.push(p);
        }
        const step = { t: 'step', ev, outEv, name, raw, status: isCall ? ev.status || 'unknown' : 'unknown', sum: isCall ? summarizeCall(name, raw) : '' };
        if (!group) group = { t: 'group', steps: [], ts: ev.occurred_at_ms };
        group.steps.push(...pending.map((r) => ({ t: 'reasoning', ev: r })));
        pending = [];
        group.steps.push(step);
      } else if (ev.kind === 'reasoning') {
        pending.push(ev);
      } else {
        flush();
        if (ev.kind === 'user_input' || ev.kind === 'response') {
          this.stats.messages++;
          out.push({ t: 'msg', ev });
        } else if (ev.kind === 'compaction') out.push({ t: 'compaction', ev });
        else if (ev.kind === 'subagent_start') continue;
      }
    }
    flush();
    for (const b of out) if (b.t === 'group') b.c = this.count([b]);
    return out;
  }

  count(blocks) {
    const c = { tools: 0, ok: 0, fail: 0, unk: 0, names: new Map() };
    for (const b of blocks) {
      if (b.t === 'group') {
        for (const s of b.steps) {
          if (s.t !== 'step') continue;
          c.tools++;
          if (s.status === 'ok') c.ok++;
          else if (s.status === 'error') c.fail++;
          else c.unk++;
          c.names.set(s.name, (c.names.get(s.name) || 0) + 1);
        }
      } else if (b.t === 'sub') {
        c.tools += b.c.tools; c.ok += b.c.ok; c.fail += b.c.fail; c.unk += b.c.unk;
        for (const [k, v] of b.c.names) c.names.set(k, (c.names.get(k) || 0) + v);
      }
    }
    return c;
  }

  link(node, chain, top) {
    node.top = top;
    if (node.t === 'group') {
      const here = [...chain, node];
      for (const s of node.steps) {
        s.top = top;
        if (s.t === 'step') {
          const a = { kind: 'tool', node: s, chain: here, top, text: `${s.ev.content}\n${s.outEv ? s.outEv.content : ''}`.toLowerCase(), key: s.ev.source_key };
          s.anchor = a;
          this.anchors.push(a);
          this.reg.set(s.ev.source_key, a);
          if (s.outEv) this.reg.set(s.outEv.source_key, a);
        } else {
          this.addAnchor(s, 'reasoning', here, top);
        }
      }
    } else if (node.t === 'sub') {
      const here = [...chain, node];
      for (const b of node.blocks) this.link(b, here, top);
    } else if (node.ev) {
      this.addAnchor(node, node.t === 'msg' ? 'msg' : 'reasoning', chain, top);
    }
  }

  addAnchor(node, kind, chain, top) {
    const a = { kind, node, chain, top, text: node.ev.content.toLowerCase(), key: node.ev.source_key };
    node.anchor = a;
    this.anchors.push(a);
    this.reg.set(node.ev.source_key, a);
  }

  render() {
    const { session, turns } = this.data;
    const start = session.started_at_ms;
    const end = session.ended_at_ms;

    const head = h('div', { class: 'ep-head' },
      h('a', { href: '#/sessions', class: 'ev-link', text: '← Todas as sessões' }),
      h('h1', { class: 'ep-title', text: 'Sessão completa' }),
      h('div', { class: 'ep-meta' },
        agentBadge(session.agent),
        session.project_name ? h('span', { class: 'pill', title: session.project_id, text: session.project_name }) : null,
        h('span', { class: 'meta-i', title: fullTime(start), text: `Início ${formatDateTime(start)}` }),
        h('span', { class: 'meta-i', title: fullTime(end), text: `Fim ${end ? (dayKey(end) === dayKey(start) ? hhmm(end) : formatDateTime(end)) : '—'}` }),
        end && start ? h('span', { class: 'meta-i', text: `Duração ${fmtDuration(end - start)}` }) : null,
        h('span', { class: 'meta-i', text: plural(turns.length, 'turno', 'turnos') }),
        h('span', { class: 'meta-i', text: `${plural(this.stats.messages, 'mensagem', 'mensagens')} · ${plural(this.stats.tools, 'ferramenta', 'ferramentas')}` }),
        h('span', { class: `pill ${this.stats.failures ? 'danger' : ''}`, text: plural(this.stats.failures, 'falha', 'falhas') }),
      ),
      idChip(session.id, `${session.id} · máquina ${session.machine}`),
    );

    this.feed = h('div', { class: 'ep-feed' });
    this.rendered = 0;
    this.lastDay = null;
    this.moreBtn = h('button', { class: 'chip', type: 'button' });
    this.moreBtn.addEventListener('click', () => this.renderChunk(EP_CHUNK));
    this.feedWrap = h('div', { class: 'ep-feedwrap' }, this.feed, this.moreBtn);
    this.renderChunk(EP_CHUNK);

    this.el.replaceChildren(...[head, this.toolbar(), this.outline(), this.feedWrap].filter(Boolean));
    this.applyFilters();
  }

  renderChunk(n) {
    const end = Math.min(this.blocks.length, this.rendered + n);
    const frag = document.createDocumentFragment();
    for (; this.rendered < end; this.rendered++) {
      const b = this.blocks[this.rendered];
      const ts = b.ev ? b.ev.occurred_at_ms : b.ts;
      if (ts && dayKey(ts) !== this.lastDay) {
        this.lastDay = dayKey(ts);
        frag.append(h('div', { class: 'ep-day', text: dayLabel(ts) }));
      }
      frag.append(this.renderBlock(b));
    }
    this.feed.append(frag);
    const left = this.blocks.length - this.rendered;
    this.moreBtn.hidden = left <= 0;
    this.moreBtn.textContent = `Carregar mais ${left} blocos`;
  }

  ensureTop(idx) {
    while (this.rendered <= idx && this.rendered < this.blocks.length) this.renderChunk(EP_CHUNK);
  }

  renderBlock(b) {
    switch (b.t) {
      case 'turn': return this.renderTurn(b);
      case 'msg': return this.renderMsg(b);
      case 'reasoning': return this.renderReasoning(b);
      case 'compaction': return this.renderCompaction(b);
      case 'group': return this.renderGroup(b);
      case 'sub': return this.renderSub(b);
      default: return h('div');
    }
  }

  renderTurn(b) {
    const turn = b.turn;
    const title = turn.objective || snippet(turn.first_input || '', 160) || 'Turno sem título';
    const end = turn.ended_at_ms;
    const header = h('section', { class: `session-turn ${this.turnId === turn.id ? 'selected' : ''}`, 'data-turn-id': turn.id, tabindex: '-1' },
      h('div', { class: 'session-turn-top' },
        h('span', { class: 'kicker', text: 'Turno' }),
        idChip(turn.id),
        turn.has_episode ? h('span', { class: 'pill ok', text: 'Episódio extraído' }) : h('span', { class: 'pill', text: 'Fila de extração' }),
      ),
      turn.episode_id
        ? h('a', { class: 'session-turn-title ev-link', href: `#/episodes/${encodeURIComponent(turn.episode_id)}`, text: title })
        : h('p', { class: 'session-turn-title', text: title }),
      h('div', { class: 'ep-meta' },
        h('span', { class: 'meta-i', title: fullTime(turn.started_at_ms), text: `Início ${formatDateTime(turn.started_at_ms)}` }),
        end ? h('span', { class: 'meta-i', text: `Duração ${fmtDuration(end - turn.started_at_ms)}` }) : null,
        END_REASONS[turn.end_reason] ? h('span', { class: 'meta-i dim', text: `encerrado por ${END_REASONS[turn.end_reason]}` }) : null,
      ),
      turn.episode ? this.episodeBox(turn.episode, turn.id) : null,
    );
    b.el = header;
    return header;
  }

  revealTurn(id) {
    const index = this.turnBlocks.get(id);
    if (index === undefined) return false;
    this.ensureTop(index);
    const block = this.blocks[index];
    block.el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    return true;
  }

  renderMsg(b) {
    const ev = b.ev;
    const user = ev.kind === 'user_input';
    const label = user ? 'Você' : (b.sub ? 'Subagente' : nameOf(ev.agent));
    const text = ev.content;
    const clampable = text.length > 900 || text.split('\n').length > EP_CLAMP_LINES;
    const content = user ? h('div', { class: 'md' }, h('p', { text })) : renderMarkdown(text);
    const wrap = h('div', { class: `clamp ${clampable ? 'clamped' : ''}` }, content);
    const el = h('div', { id: `ev-${ev.source_key}`, class: `msg ${user ? 'user' : 'assistant'}`, 'data-nav': '1', tabindex: '0' },
      h('div', { class: 'msg-head' },
        h('span', { class: 'msg-who', text: label }),
        h('time', { class: 'dim', title: fullTime(ev.occurred_at_ms), text: hhmm(ev.occurred_at_ms) }),
      ),
      wrap,
    );
    if (clampable) {
      const btn = h('button', { class: 'ep-link', type: 'button', text: 'mostrar mais' });
      const toggle = () => {
        const c = wrap.classList.toggle('clamped');
        btn.textContent = c ? 'mostrar mais' : 'mostrar menos';
      };
      btn.addEventListener('click', toggle);
      el.addEventListener('keydown', (e) => { if (e.key === 'Enter' && e.target === el) toggle(); });
      el.append(btn);
      b.expand = (v) => { wrap.classList.toggle('clamped', !v); btn.textContent = v ? 'mostrar menos' : 'mostrar mais'; };
    }
    b.el = el;
    return el;
  }

  renderReasoning(b) {
    const ev = b.ev;
    const fold = new Fold({
      cls: 'reasoning',
      head: [h('span', { class: 'msg-who', text: 'Raciocínio' }), h('span', { class: 'step-sum', text: snippet(ev.content, 100) }), h('time', { class: 'dim', title: fullTime(ev.occurred_at_ms), text: hhmm(ev.occurred_at_ms) })],
      build: () => h('div', { class: 'ep-think' }, ev.content),
    });
    fold.el.id = `ev-${ev.source_key}`;
    b.fold = fold;
    b.el = fold.el;
    return fold.el;
  }

  renderCompaction(b) {
    const fold = new Fold({
      cls: 'compaction',
      head: [h('span', { class: 'msg-who', text: 'Contexto compactado' }), h('time', { class: 'dim', title: fullTime(b.ev.occurred_at_ms), text: hhmm(b.ev.occurred_at_ms) })],
      build: () => h('div', { class: 'ep-think' }, b.ev.content),
    });
    b.fold = fold;
    b.el = fold.el;
    return fold.el;
  }

  countsLabel(c) {
    return [
      `${plural(c.tools, 'ferramenta', 'ferramentas')} ·`,
      h('span', { class: 'c-ok', title: 'Sucesso', text: ` ${c.ok} ✓` }),
      c.fail ? h('span', { class: 'c-fail', title: 'Falhas', text: ` ${c.fail} ✕` }) : null,
      c.unk ? h('span', { class: 'dim', title: 'Sem resultado', text: ` ${c.unk} •` }) : null,
    ];
  }

  topNames(c) {
    return [...c.names.entries()].sort((a, b) => b[1] - a[1]).slice(0, 4).map(([k, v]) => (v > 1 ? `${k}×${v}` : k)).join(' · ');
  }

  renderGroup(g) {
    const c = g.c;
    const fold = new Fold({
      cls: `grp ${c.fail ? 'has-fail' : ''}`,
      head: [
        h('span', { class: 'chev', 'aria-hidden': 'true', text: '▸' }),
        h('span', { class: 'grp-sum' }, ...this.countsLabel(c)),
        c.fail ? h('span', { class: 'pill danger', text: 'contém falhas' }) : null,
        h('span', { class: 'step-sum', text: this.topNames(c) }),
        h('time', { class: 'dim', title: fullTime(g.ts), text: hhmm(g.ts) }),
      ],
      build: () => g.steps.map((s) => (s.t === 'step' ? this.renderStep(s) : this.renderReasoning(s))),
    });
    g.fold = fold;
    g.el = fold.el;
    return fold.el;
  }

  renderSub(sb) {
    const c = sb.c;
    const fold = new Fold({
      cls: `grp sub ${c.fail ? 'has-fail' : ''}`,
      head: [
        h('span', { class: 'chev', 'aria-hidden': 'true', text: '▸' }),
        h('span', { class: 'msg-who', text: 'Subagente' }),
        h('span', { class: 'mono dim', text: snippet(sb.session, 10) }),
        h('span', { class: 'grp-sum' }, ...this.countsLabel(c)),
        c.fail ? h('span', { class: 'pill danger', text: 'contém falhas' }) : null,
        h('time', { class: 'dim', title: fullTime(sb.ts), text: hhmm(sb.ts) }),
      ],
      build: () => {
        const kids = [];
        if (sb.prompt) {
          const pf = new Fold({
            cls: 'subprompt',
            head: [h('span', { class: 'chev', 'aria-hidden': 'true', text: '▸' }), h('span', { class: 'msg-who', text: 'Prompt inicial' }), h('span', { class: 'step-sum', text: snippet(sb.prompt, 100) })],
            build: () => renderMarkdown(sb.prompt),
          });
          sb.promptFold = pf;
          kids.push(pf.el);
        }
        for (const b of sb.blocks) {
          b.sub = true;
          kids.push(this.renderBlock(b));
        }
        return kids;
      },
    });
    sb.fold = fold;
    sb.el = fold.el;
    return fold.el;
  }

  renderStep(s) {
    const ev = s.ev;
    const st = STATUS_UI[s.status] ? s.status : 'unknown';
    const fold = new Fold({
      cls: `step st-${st} ${st === 'error' ? 'fail' : ''}`,
      head: [
        statusDot(st),
        h('span', { class: 'step-name', text: s.name }),
        h('span', { class: 'step-sum mono', title: s.sum, text: s.sum }),
        h('time', { class: 'dim', title: fullTime(ev.occurred_at_ms), text: hhmm(ev.occurred_at_ms) }),
      ],
      build: () => {
        const ui = {};
        s.ui = ui;
        const kids = [];
        if (s.ev.kind === 'tool_call') kids.push(h('div', { class: 'ep-sec' }, h('span', { class: 'kicker', text: 'Argumentos' }), argsView(s.raw)));
        kids.push(h('div', { class: 'ep-sec' },
          h('span', { class: 'kicker', text: `Saída · ${STATUS_UI[st].label}` }),
          s.outEv && s.outEv.content ? outputView(s.outEv.content, ui) : h('p', { class: 'dim', text: 'Sem saída registrada.' }),
        ));
        return kids;
      },
    });
    fold.el.id = `ev-${ev.source_key}`;
    s.fold = fold;
    s.el = fold.el;
    return fold.el;
  }

  episodeBox(episode, turnId) {
    if (!episode) {
      return h('div', { class: 'episode-box' }, h('p', { class: 'note', text: 'Episódio ainda não extraído para este turno.' }));
    }
    const body = h('div', { class: 'episode-box' },
      ...[
        ...episodeSections(episode),
        h('a', { class: 'ev-link', href: `#/episodes/${encodeURIComponent(turnId)}`, text: 'Abrir na tela de episódios →' }),
      ].filter(Boolean),
    );
    return h('details', { class: 'episode-fold' },
      h('summary', null, h('span', { class: 'kicker', text: 'Episódio extraído deste turno' }), h('span', { class: 'episode-fold-obj', text: snippet(episodeTitle(episode), 140) })),
      body,
    );
  }

  outline() {
    const inputs = this.blocks.filter((b) => b.t === 'msg' && b.ev.kind === 'user_input');
    if (inputs.length < 2) return null;
    const list = h('ol', { class: 'ep-outline' }, ...inputs.map((b) => {
      const a = h('a', { class: 'ev-link', href: '#' }, h('span', { class: 'dim', text: hhmm(b.ev.occurred_at_ms) }), ' ', snippet(b.ev.content, 90));
      a.addEventListener('click', (e) => { e.preventDefault(); this.reveal(b.ev.source_key); });
      return h('li', null, a);
    }));
    const fold = new Fold({ cls: 'outline', head: [h('span', { class: 'chev', 'aria-hidden': 'true', text: '▸' }), h('span', { class: 'msg-who', text: `Roteiro · ${inputs.length} entradas do usuário` })], build: () => list });
    return fold.el;
  }

  toolbar() {
    const chip = (key, label) => {
      const b = h('button', { class: 'chip', type: 'button', 'aria-pressed': String(this.filters[key]), text: label });
      b.addEventListener('click', () => {
        this.filters[key] = !this.filters[key];
        b.setAttribute('aria-pressed', String(this.filters[key]));
        if (key === 'failures' && this.filters.failures) this.openFailures();
        this.applyFilters();
        if (this.query) this.runSearch(this.query, false);
      });
      return b;
    };
    this.search = h('input', { class: 'ep-search', type: 'search', placeholder: 'Buscar na sessão ( / )', 'aria-label': 'Buscar na sessão' });
    let timer = null;
    this.search.addEventListener('input', () => { clearTimeout(timer); timer = setTimeout(() => this.runSearch(this.search.value.trim(), true), 200); });
    this.search.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault(); this.step(e.shiftKey ? -1 : 1); }
      else if (e.key === 'Escape') { this.search.value = ''; this.runSearch('', false); this.search.blur(); }
    });
    this.counter = h('span', { class: 'dim ep-count', 'aria-live': 'polite' });
    const nav = (d, t, label) => h('button', { class: 'chip icon', type: 'button', 'aria-label': label, title: label, text: t, onClick: () => this.step(d) });
    return h('div', { class: 'ep-toolbar' },
      h('div', { class: 'ep-chips' },
        chip('messages', 'Mensagens'), chip('tools', 'Ferramentas'), chip('reasoning', 'Raciocínio'), chip('failures', 'Só falhas'),
        h('button', { class: 'chip', type: 'button', text: 'Expandir tudo', onClick: () => this.setAll(true) }),
        h('button', { class: 'chip', type: 'button', text: 'Recolher tudo', onClick: () => this.setAll(false) }),
      ),
      h('div', { class: 'ep-searchbox' }, this.search, nav(-1, '↑', 'Resultado anterior'), nav(1, '↓', 'Próximo resultado'), this.counter),
    );
  }

  applyFilters() {
    const f = this.filters;
    const c = this.feedWrap.classList;
    c.toggle('hide-msg', !f.messages);
    c.toggle('hide-tools', !f.tools);
    c.toggle('hide-reasoning', !f.reasoning);
    c.toggle('only-fail', f.failures);
  }

  openFailures() {
    this.ensureTop(this.blocks.length);
    const visit = (nodes) => {
      for (const b of nodes) {
        if ((b.t === 'group' || b.t === 'sub') && b.c.fail && b.fold) {
          b.fold.open(true);
          if (b.t === 'sub') visit(b.blocks);
        }
      }
    };
    visit(this.blocks);
  }

  setAll(open) {
    if (open) this.ensureTop(this.blocks.length);
    const visit = (nodes) => {
      for (const b of nodes) {
        if (b.t === 'group') {
          if (!b.fold) continue;
          b.fold.open(open);
          if (open || b.fold.built) b.steps.forEach((s) => s.fold && s.fold.open(open));
        } else if (b.t === 'sub') {
          if (!b.fold) continue;
          b.fold.open(open);
          if (b.promptFold) b.promptFold.open(open);
          if (open || b.fold.built) visit(b.blocks);
        } else if (b.expand) b.expand(open);
        else if (b.fold) b.fold.open(open);
      }
    };
    visit(this.blocks);
    if (open) visit(this.blocks);
  }

  reveal(key, query) {
    const a = this.reg.get(key);
    if (!a) return false;
    this.ensureTop(a.top);
    for (const n of a.chain) if (n.fold) n.fold.open(true);
    const node = a.node;
    if (node.fold) node.fold.open(true);
    if (node.expand && a.kind === 'msg') node.expand(true);
    if (query && node.ui && node.ui.showAll && node.outEv && node.outEv.content.toLowerCase().indexOf(query.toLowerCase()) > EP_OUTPUT_CHARS) node.ui.showAll();
    const el = node.el;
    if (!el) return false;
    this.clearHighlight();
    el.classList.add('flash');
    this.flashed = el;
    if (query) markIn(el, query);
    const hit = el.querySelector('mark.ep-hit');
    (hit || el).scrollIntoView({ behavior: 'smooth', block: 'center' });
    return true;
  }

  clearHighlight() {
    if (this.flashed) {
      this.flashed.classList.remove('flash');
      clearMarks(this.flashed);
      this.flashed = null;
    }
  }

  visible(a) {
    const f = this.filters;
    if (a.kind === 'msg') return f.messages && !f.failures;
    if (a.kind === 'reasoning') return f.reasoning && !f.failures;
    return f.tools && (!f.failures || a.node.status === 'error');
  }

  runSearch(q, jump) {
    this.clearHighlight();
    this.query = q;
    this.matches = q ? this.anchors.filter((a) => a.text.includes(q.toLowerCase()) && this.visible(a)) : [];
    this.matchIdx = -1;
    this.counter.textContent = q ? `${this.matches.length} resultado${this.matches.length === 1 ? '' : 's'}` : '';
    if (jump && this.matches.length) this.step(1);
  }

  step(d) {
    if (!this.matches.length) return;
    this.matchIdx = (this.matchIdx + d + this.matches.length) % this.matches.length;
    this.counter.textContent = `${this.matchIdx + 1}/${this.matches.length}`;
    this.reveal(this.matches[this.matchIdx].key, this.query);
  }

  handleKey(e) {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const t = e.target;
    const typing = t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT' || t.isContentEditable);
    if (typing) return;
    if (e.key === '/') {
      e.preventDefault();
      this.search.focus();
      this.search.select();
    } else if (e.key === 'j' || e.key === 'k') {
      const items = [...this.feedWrap.querySelectorAll('[data-nav]')].filter((n) => n.offsetParent !== null);
      if (!items.length) return;
      const cur = items.indexOf(document.activeElement);
      let next;
      if (cur >= 0) next = Math.max(0, Math.min(items.length - 1, cur + (e.key === 'j' ? 1 : -1)));
      else {
        const top = this.el.parentElement ? this.el.parentElement.getBoundingClientRect().top : 0;
        const vis = items.findIndex((n) => n.getBoundingClientRect().top > top + 80);
        next = vis < 0 ? items.length - 1 : vis;
      }
      e.preventDefault();
      items[next].focus();
      items[next].scrollIntoView({ block: 'center' });
    }
  }
}


// BEGIN activity-page
const LEFT_OUT_REASONS = { below_gate: 'abaixo do limiar', already_delivered: 'já entregue na sessão', over_limit: 'acima do limite' };

class ActivityPage {
  constructor() {
    this.deliveries = [];
    this.onlyInjected = true;
    this.el = h('div', { class: 'page' });
  }

  async mount() {
    try {
      this.deliveries = await api(`/api/activity?only_injected=${this.onlyInjected ? 1 : 0}`);
      this.render();
    } catch (e) {
      this.el.replaceChildren(h('p', { class: 'error', text: `Erro: ${e.message}` }));
    }
  }

  numbers(k) {
    if (!k) return null;
    const parts = [`cosseno ${dec(k.best_cosine)}`];
    if (k.bm25_rank) parts.push(`BM25 #${k.bm25_rank}`);
    if (k.vector_rank) parts.push(`vetor #${k.vector_rank}`);
    if (k.project_boost) parts.push(`projeto +${dec(k.project_boost)}`);
    if (k.host_boost) parts.push(`host +${dec(k.host_boost)}`);
    parts.push(`score ${dec(k.score, 4)}`);
    return parts.join(' · ');
  }

  candidate(c) {
    const reason = c.injected ? 'injetado' : (LEFT_OUT_REASONS[c.left_out] || 'não injetado');
    return h('div', { class: `cand ${c.injected ? 'injected' : 'left-out'}` },
      h('span', { class: `pill ${c.injected ? 'ok' : ''}`, text: reason }),
      h('span', { class: 'cand-title', text: c.title || c.episode_id }),
      h('span', { class: 'mono cand-numbers', text: [c.episode_id, c.project_name, this.numbers(c.components)].filter(Boolean).join(' · ') }),
      c.opened ? h('span', { class: 'pill ok', text: 'aberto' }) : null);
  }

  mcpCall(d) {
    const args = d.arguments || {};
    const what = d.tool === 'search_episodes' ? args.query : (args.id || '');
    const summary = h('summary', { class: 'delivery-line' },
      h('span', { class: 'mono delivery-time', text: formatDateTime(d.delivered_at_ms) }),
      h('span', { class: 'pill', text: 'MCP' }),
      h('span', { class: 'mono', text: d.tool }),
      h('span', { class: 'delivery-prompt', text: what || '' }),
      h('span', { class: 'mono cand-numbers', text: [d.client, d.mcp_session].filter(Boolean).join(' · ') }),
      d.ok ? null : h('span', { class: 'pill', text: 'erro' }));
    return h('details', { class: 'surface delivery-row' }, summary,
      h('div', { class: 'delivery-body' },
        h('span', { class: 'kicker', text: 'Parâmetros' }),
        h('pre', { class: 'ep-pre', text: JSON.stringify(d.params || args, null, 2) }),
        h('span', { class: 'kicker', text: 'Resposta' }),
        d.result ? h('pre', { class: 'ep-pre', text: d.result }) : h('p', { class: 'note', text: 'Sem resposta registrada.' }),
        d.response ? h('details', null, h('summary', { class: 'note', text: 'Resposta JSON-RPC completa' }), h('pre', { class: 'ep-pre', text: JSON.stringify(d.response, null, 2) })) : null));
  }

  group(d) {
    if (d.kind === 'mcp_call') return this.mcpCall(d);
    const start = d.kind === 'session_start';
    const injected = d.candidates.filter((c) => c.injected).length;
    const summary = h('summary', { class: 'delivery-line' },
      h('span', { class: 'mono delivery-time', text: formatDateTime(d.delivered_at_ms) }),
      agentBadge(d.agent),
      h('span', { class: 'pill', text: start ? 'Início' : 'Prompt' }),
      h('span', { class: 'delivery-prompt', text: start ? (d.project_name || 'Índice da sessão') : d.prompt }),
      h('span', { class: `delivery-count ${injected ? 'has' : ''}`, text: start && !d.candidates.length ? '' : `${injected} injetado${injected === 1 ? '' : 's'} · ${d.candidates.length} candidato${d.candidates.length === 1 ? '' : 's'}` }));
    const body = h('div', { class: 'delivery-body' },
      start ? (d.text ? h('pre', { class: 'ep-pre', text: d.text }) : null) : h('p', { class: 'delivery-full', text: d.prompt }),
      d.candidates.length
        ? h('div', { class: 'cand-list' }, ...d.candidates.map((c) => this.candidate(c)))
        : h('p', { class: 'note', text: 'Nenhum episódio candidato.' }));
    return h('details', { class: 'surface delivery-row' }, summary, body);
  }

  render() {
    const head = h('div', { class: 'page-head' },
      h('div', null, h('h1', { text: 'Atividade' }),
        h('p', { class: 'sub', text: 'Episódios entregues a cada prompt e no início de cada sessão, com os números do recall, e as chamadas das ferramentas MCP' })));
    const feed = h('div', { class: 'feed' });
    const count = h('span', { class: 'note' });
    const draw = () => {
      const shown = this.deliveries;
      count.replaceChildren(`${shown.length}`);
      if (!shown.length) feed.replaceChildren(h('div', { class: 'surface', text: this.onlyInjected ? 'Nenhum prompt com injeção.' : 'Nenhuma entrega registrada ainda.' }));
      else feed.replaceChildren(...shown.map((d) => this.group(d)));
    };
    const filter = h('label', { class: 'cfg-switch' },
      h('input', { type: 'checkbox', checked: this.onlyInjected, onChange: (e) => { this.onlyInjected = e.target.checked; this.mount(); } }),
      h('span', { class: 'cfg-switch-ui', 'aria-hidden': 'true' }), h('span', { text: 'Só com injeção' }));
    draw();
    this.el.replaceChildren(head, h('div', { class: 'row-between' }, filter, count), feed);
  }
}
// END activity-page

// ============================================================================ ImportPanel and DashboardPage

// BEGIN import-panel
class ImportPanel {
  constructor(onUpdate) {
    this.onUpdate = onUpdate;
    this.selectedAgents = { antigravity: true, 'claude-code': true, codex: true, opencode: true };
    this.selectedPeriod = '3d';
    this.customPeriod = '';
    this.allHistoryConfirmed = false;
    this.projectPath = '';
    this.importStatus = null;
    this.errorMessage = null;
    this.pollTimer = null;
    this.mounted = false;
  }

  async mount() {
    // The settings page calls this on every render; mounting twice would re-fetch and re-render forever.
    if (this.mounted) return;
    this.mounted = true;
    try {
      const stRes = await api('/api/import/status');
      this.importStatus = stRes.state || stRes;
      if (this.importStatus && this.importStatus.running) {
        this.startPolling();
      }
      if (this.onUpdate) this.onUpdate();
    } catch (_) {}
  }

  unmount() {
    this.mounted = false;
    this.stopPolling();
  }

  stopPolling() {
    if (this.pollTimer) {
      clearInterval(this.pollTimer);
      this.pollTimer = null;
    }
  }

  startPolling() {
    if (this.pollTimer) return;
    this.pollTimer = setInterval(async () => {
      if (!this.mounted) {
        this.stopPolling();
        return;
      }
      try {
        const res = await api('/api/import/status');
        const st = res.state || res;
        this.importStatus = st;
        if (!st.running) {
          this.stopPolling();
        }
        if (this.onUpdate) this.onUpdate();
      } catch (err) {
        console.error('Polling de importação:', err);
      }
    }, 800);
  }

  async startImport(dryRun = false) {
    this.errorMessage = null;

    let since = null;
    let all = false;
    if (this.selectedPeriod === 'all') {
      if (!this.allHistoryConfirmed) {
        this.errorMessage = 'Confirme explicitamente que deseja importar todo o histórico antes de prosseguir.';
        if (this.onUpdate) this.onUpdate();
        return;
      }
      all = true;
    } else if (this.selectedPeriod === 'custom') {
      const val = (this.customPeriod || '').trim();
      if (!val) {
        this.errorMessage = 'Informe um período relativo válido (ex.: 12h, 3d, 7d, 2w).';
        if (this.onUpdate) this.onUpdate();
        return;
      }
      since = val;
    } else {
      since = this.selectedPeriod;
    }

    const agents = Object.keys(this.selectedAgents).filter((k) => this.selectedAgents[k]);
    if (agents.length === 0) {
      this.errorMessage = 'Selecione ao menos um agente para a importação.';
      if (this.onUpdate) this.onUpdate();
      return;
    }

    const payload = {
      all,
      since: since || undefined,
      agents,
      dry_run: dryRun,
    };

    if (this.projectPath && this.projectPath.trim()) {
      payload.project = this.projectPath.trim();
    }

    try {
      const res = await post('/api/import/start', payload);
      if (res && res.ok) {
        const stRes = await api('/api/import/status');
        this.importStatus = stRes.state || stRes;
        this.startPolling();
        if (this.onUpdate) this.onUpdate();
      }
    } catch (e) {
      this.errorMessage = e.message || 'Falha ao iniciar importação';
      if (this.onUpdate) this.onUpdate();
    }
  }

  async stopImport() {
    try {
      await post('/api/import/stop');
      const stRes = await api('/api/import/status');
      this.importStatus = stRes.state || stRes;
      if (this.onUpdate) this.onUpdate();
    } catch (e) {
      this.errorMessage = `Erro ao parar importação: ${e.message}`;
      if (this.onUpdate) this.onUpdate();
    }
  }

  render() {
    const isRunning = this.importStatus && this.importStatus.running;

    // Form fields
    const periodSelect = h(
      'select',
      {
        class: 'field',
        id: 'import-period-select',
        disabled: isRunning,
        onChange: (e) => {
          this.selectedPeriod = e.target.value;
          if (this.onUpdate) this.onUpdate();
        },
      },
      h('option', { value: '12h', selected: this.selectedPeriod === '12h', text: 'Últimas 12 horas (12h)' }),
      h('option', { value: '3d', selected: this.selectedPeriod === '3d', text: 'Últimos 3 dias (3d)' }),
      h('option', { value: '7d', selected: this.selectedPeriod === '7d', text: 'Últimos 7 dias (7d)' }),
      h('option', { value: '2w', selected: this.selectedPeriod === '2w', text: 'Últimas 2 semanas (2w)' }),
      h('option', { value: '30d', selected: this.selectedPeriod === '30d', text: 'Últimos 30 dias (30d)' }),
      h('option', { value: 'custom', selected: this.selectedPeriod === 'custom', text: 'Outro período relativo…' }),
      h('option', { value: 'all', selected: this.selectedPeriod === 'all', text: 'Todo o histórico disponível' }),
    );

    let periodExtra = null;
    if (this.selectedPeriod === 'custom') {
      periodExtra = h('input', {
        type: 'text',
        class: 'field',
        placeholder: 'Ex.: 6h, 5d, 4w, 30m',
        value: this.customPeriod,
        disabled: isRunning,
        onInput: (e) => { this.customPeriod = e.target.value; },
      });
    } else if (this.selectedPeriod === 'all') {
      periodExtra = h(
        'div',
        { class: 'import-all-warning' },
        h('span', { text: '⚠️ Importar todo o histórico pode ler centenas de sessões antigas e levar mais tempo.' }),
        h(
          'label',
          { style: { display: 'flex', gap: '8px', alignItems: 'center', cursor: 'pointer' } },
          h('input', {
            type: 'checkbox',
            checked: this.allHistoryConfirmed,
            disabled: isRunning,
            onChange: (e) => { this.allHistoryConfirmed = e.target.checked; },
          }),
          h('span', { text: 'Tenho certeza e confirmo a importação de todo o histórico disponível' }),
        ),
      );
    }

    const agentsRow = h(
      'div',
      { style: { display: 'flex', gap: '16px', flexWrap: 'wrap' } },
      ...Object.keys(AGENT_NAMES).map((a) =>
        h(
          'label',
          { style: { display: 'flex', gap: '6px', alignItems: 'center', cursor: 'pointer' } },
          h('input', {
            type: 'checkbox',
            checked: this.selectedAgents[a],
            disabled: isRunning,
            onChange: (e) => { this.selectedAgents[a] = e.target.checked; },
          }),
          h('span', { class: 'agent-dot', style: { color: colorOf(a), background: colorOf(a) } }),
          nameOf(a),
        ),
      ),
    );

    const projectInput = h('input', {
      type: 'text',
      class: 'field',
      placeholder: '/caminho/do/projeto (opcional: filtra apenas conversas associadas a este diretório)',
      value: this.projectPath,
      disabled: isRunning,
      onInput: (e) => { this.projectPath = e.target.value; },
    });

    const actionButtons = isRunning
      ? h(
          'div',
          { class: 'import-actions-row' },
          h('button', {
            class: 'btn danger',
            text: '⏹ Parar importação',
            onClick: () => this.stopImport(),
          }),
          h('span', { class: 'pill warm', text: `⏳ Em execução: ${this.importStatus.phase || 'processando'}` }),
        )
      : h(
          'div',
          { class: 'import-actions-row' },
          h('button', {
            class: 'btn primary',
            text: 'Importar histórico',
            onClick: () => this.startImport(false),
          }),
          h('button', {
            class: 'btn',
            text: 'Simular (dry-run)',
            onClick: () => this.startImport(true),
          }),
          h('span', { class: 'note', style: { margin: '0' }, text: 'A simulação mostra sessões, eventos e turnos sem gravar nada no banco.' }),
        );

    // Import status & progress widget
    let statusWidget = null;
    if (this.importStatus && (this.importStatus.phase || this.importStatus.running || this.importStatus.report)) {
      const st = this.importStatus;
      const isDone = st.phase === 'concluído';
      const isInterrupted = st.phase === 'interrompido' || st.phase === 'parado';
      const isError = st.phase === 'erro';

      const phasePillClass = isDone ? 'pill ok' : isError ? 'pill danger' : isInterrupted ? 'pill warm' : 'pill warm';
      const phaseIcon = isDone ? '✓ ' : isError ? '✕ ' : isInterrupted ? '⏹ ' : '⏳ ';

      const agentBoxes = (st.agents || []).map((ag) => {
        const agPercent = ag.percent || (ag.phase === 'concluído' ? 100 : 0);
        return h(
          'div',
          { class: 'import-agent-box' },
          h(
            'div',
            { class: 'import-agent-header' },
            h(
              'div',
              { style: { display: 'flex', gap: '8px', alignItems: 'center' } },
              agentBadge(ag.name),
              h('span', { class: 'kicker', text: `Fase: ${ag.phase}` }),
            ),
            h('span', { class: 'mono', style: { fontSize: '12px', fontWeight: '500' }, text: `${agPercent}%` }),
          ),
          h(
            'div',
            { class: 'progress-bar' },
            h('div', { class: 'progress-fill', style: { width: `${agPercent}%`, background: colorOf(ag.name) } }),
          ),
          h(
            'div',
            { style: { display: 'flex', gap: '12px', flexWrap: 'wrap', fontSize: '13px', color: 'var(--soft)' } },
            h('span', null, h('strong', { text: nf(ag.sessions) }), ' sessões'),
            h('span', null, h('strong', { text: nf(ag.events_read) }), ' eventos lidos'),
            h('span', null, h('strong', { text: nf(ag.events_inserted) }), ' novos gravados'),
            h('span', null, h('strong', { text: nf(ag.events_already_present) }), ' já existiam'),
            h('span', null, h('strong', { text: nf(ag.events_filtered) }), ' filtrados'),
            h('span', null, '~', h('strong', { text: nf(ag.turns) }), ' turnos'),
          ),
          h('div', { style: { fontSize: '12px', color: 'var(--muted)' }, text: `📅 Período: ${ag.period_covered || 'nenhum evento'}` }),
          ag.error ? h('p', { class: 'error', style: { margin: '4px 0 0' }, text: `Erro: ${ag.error}` }) : null,
        );
      });

      const totalRead = st.report ? st.report.total_read : (st.imported + st.already_present);
      const totalTurns = st.report ? st.report.total_turns : (st.agents || []).reduce((acc, a) => acc + (a.turns || 0), 0);

      statusWidget = h(
        'div',
        { class: 'import-status-box' },
        h(
          'div',
          { style: { display: 'flex', justifyContent: 'space-between', alignItems: 'center', flexWrap: 'wrap', gap: '10px' } },
          h(
            'div',
            { style: { display: 'flex', gap: '8px', alignItems: 'center', flexWrap: 'wrap' } },
            h('span', { class: phasePillClass, text: `${phaseIcon}${st.phase.toUpperCase()}` }),
            st.dry_run ? h('span', { class: 'pill', text: 'Simulação (Dry-run)' }) : null,
            h('span', { style: { fontSize: '14px', fontWeight: '500' }, text: st.detail }),
          ),
        ),
        h(
          'div',
          { class: 'metrics-row' },
          h('div', { class: 'metric-tile' }, h('span', { class: 'kicker', text: 'Eventos lidos' }), h('span', { class: 'num', text: nf(totalRead) })),
          h('div', { class: 'metric-tile' }, h('span', { class: 'kicker', text: st.dry_run ? 'Novos (dry-run)' : 'Novos gravados' }), h('span', { class: 'num', style: { color: st.dry_run ? 'inherit' : 'var(--success)' }, text: st.dry_run ? '0' : nf(st.imported) })),
          h('div', { class: 'metric-tile' }, h('span', { class: 'kicker', text: 'Já existentes' }), h('span', { class: 'num', text: nf(st.already_present) })),
          h('div', { class: 'metric-tile' }, h('span', { class: 'kicker', text: 'Filtrados' }), h('span', { class: 'num', text: nf(st.filtered) })),
          h('div', { class: 'metric-tile' }, h('span', { class: 'kicker', text: 'Turnos' }), h('span', { class: 'num', text: nf(totalTurns) })),
        ),
        agentBoxes.length > 0 ? h('div', { style: { display: 'flex', flexDirection: 'column', gap: '10px' } }, ...agentBoxes) : null,
        st.error ? h('div', { class: 'error-msg', text: `Erro: ${st.error}` }) : null,
      );
    }

    return h(
      'section',
      { class: 'surface cfg-panel' },
      h('div', { class: 'cfg-panel-head' },
        h('h2', { text: 'Importar histórico de sessões' }),
        h('p', { class: 'note', text: 'Varre o histórico dos agentes de código, segmenta turnos e enfileira para extração com corte cronológico e idempotência.' }),
      ),
      h(
        'div',
        { class: 'import-form-grid' },
        h(
          'div',
          { class: 'import-field-group' },
          h('label', { class: 'import-field-label', text: 'Período de histórico (obrigatório):' }),
          periodSelect,
          periodExtra,
        ),
        h(
          'div',
          { class: 'import-field-group' },
          h('label', { class: 'import-field-label', text: 'Agentes de origem:' }),
          agentsRow,
        ),
        h(
          'div',
          { class: 'import-field-group' },
          h('label', { class: 'import-field-label', text: 'Projeto / Diretório (opcional):' }),
          projectInput,
        ),
        this.errorMessage ? h('div', { class: 'error-msg', text: `⚠️ ${this.errorMessage}` }) : null,
        actionButtons,
      ),
      statusWidget,
    );
  }
}
// END import-panel

class DashboardPage {
  constructor() {
    this.data = null;
    this.stages = null;
    this.el = h('div', { class: 'page' });
  }

  async mount() {
    await this.load();
    this.timer = setInterval(() => this.load(), 5000);
  }

  unmount() { clearInterval(this.timer); }

  async load() {
    try {
      const [data, stages] = await Promise.all([api('/api/dashboard'), api('/api/stages').catch(() => null)]);
      this.data = data;
      this.stages = stages;
      this.render();
    } catch (error) {
      this.el.replaceChildren(h('p', { class: 'error', text: `Erro: ${error.message}` }));
    }
  }

  async retryErrors() {
    try {
      await post('/api/pipeline/retry');
      await this.load();
    } catch (error) {
      this.el.prepend(h('p', { class: 'error', text: `Erro ao tentar de novo: ${error.message}` }));
    }
  }

  render() {
    if (!this.data) return;
    const { queues, totals, timings, import: imp } = this.data;
    const deliveries = this.data.deliveries || {};
    const deliveryMetric = (label, value, note) => h('div', { class: 'totals-col' },
      h('div', { class: 'totals-metric' }, h('span', { class: 'kicker', text: label }), h('span', { class: 'num', text: value })),
      h('span', { class: 'note', text: note }));
    const stageDefs = [
      ['chain', 'Encadeamento'], ['extract', 'Extração'],
      ['index', 'Indexação'],
    ];
    const stageMap = new Map((this.stages?.stages || []).map((stage) => [stage.id, stage]));
    const stageTiles = stageDefs.map(([id, label]) => {
      const stage = stageMap.get(id);
      return h('div', { class: 'surface stage-tile' },
        h('div', { class: 'stage-tile-head' }, h('h3', { text: label }),
          h('span', { class: `pill ${stage?.enabled ? 'ok' : ''}`, text: stage ? (stage.enabled ? 'Ligado' : 'Desligado') : 'Status indisponível' })),
        h('div', { class: 'stage-tile-body' },
          h('div', { class: 'stage-meta-row' }, h('span', { class: 'kicker', text: 'Em processamento:' }),
            h('span', { class: 'mono', text: stage?.current || 'Nenhum' })),
          h('div', { class: 'stage-meta-row' }, h('span', { class: 'kicker', text: 'Última execução:' }),
            h('span', { class: 'mono', text: formatDateTime(stage?.last_run_ms) }))));
    });
    const queueDefs = [
      ['extraction', 'Extração', 'Turnos aguardando extração'],
      ['review', 'Revisão', 'Jobs aguardando decisão'],
      ['error', 'Erros', 'Jobs com falha persistente'],
    ];
    const queueTiles = queueDefs.map(([id, label, description]) => {
      const queue = queues[id] || {};
      return h('div', { class: 'metric-tile queue-tile' },
        h('span', { class: 'kicker', text: label }),
        h('span', { class: 'num', text: nf(queue.count) }),
        h('span', { class: 'note', text: description }),
        h('span', { class: 'mono', text: queue.oldest_age_ms == null ? 'Fila vazia' : `Mais antigo: há ${formatSecs(queue.oldest_age_ms / 1000)}` }));
    });
    const totalMetric = (label, count) => h('div', { class: 'totals-col' },
      h('div', { class: 'totals-metric' }, h('span', { class: 'kicker', text: label }), h('span', { class: 'num', text: nf(count) })));
    const timingRows = (timings.stages || []).filter((stage) => stageDefs.some(([id]) => id === stage.stage));
    const name = new Map(stageDefs);
    const timingsTable = h('div', { class: 'timings-scroll' }, h('table', { class: 'jobs-table' },
      h('thead', null, h('tr', null, ...['Estágio', 'Chamadas', 'Falhas', 'Duração média', 'P50', 'P95'].map((label) => h('th', { text: label })))),
      h('tbody', null, ...timingRows.map((stage) => h('tr', null,
        h('td', { text: name.get(stage.stage) }),
        h('td', { class: 'mono', text: nf(stage.calls) }),
        h('td', { class: 'mono', text: nf(stage.failures) }),
        h('td', { class: 'mono', text: `${Math.round(stage.wall_ms_mean)} ms` }),
        h('td', { class: 'mono', text: `${Math.round(stage.wall_ms_p50)} ms` }),
        h('td', { class: 'mono', text: `${Math.round(stage.wall_ms_p95)} ms` }))))));
    this.el.replaceChildren(
      h('div', { class: 'page-head' }, h('div', null, h('h1', { text: 'Painel' }),
        h('p', { class: 'sub', text: 'Filas, totais e execução dos três estágios' })),
        h('button', { class: 'btn', type: 'button', text: 'Tentar novamente erros', onClick: () => this.retryErrors() })),
      h('div', { class: 'surface dashboard-import-line' },
        h('span', { class: 'kicker', text: 'Importação' }),
        h('span', { text: imp.running ? `${imp.phase || 'Em andamento'} · ${nf(imp.percent)}%` : 'Parada' }),
        h('a', { class: 'ev-link', href: '#/settings/import', text: 'Abrir importação →' })),
      h('section', null, h('h2', { class: 'section-title', text: 'Estágios do daemon' }), h('div', { class: 'stage-grid' }, ...stageTiles)),
      h('section', null, h('h2', { class: 'section-title', text: 'Filas de processamento' }), h('div', { class: 'metrics-row' }, ...queueTiles)),
      h('section', { class: 'surface totals-panel' }, h('h2', { text: 'Totais acumulados' }),
        h('div', { class: 'totals-grid' },
          totalMetric('Turnos', totals.turns), totalMetric('Episódios', totals.episodes))),
      h('section', { class: 'surface totals-panel' }, h('h2', { text: 'Atividade' }),
        h('div', { class: 'totals-grid' },
          deliveryMetric('Prompts com episódio injetado', `${nf(deliveries.prompts_with_injection)} de ${nf(deliveries.prompts)}`,
            `${nf(deliveries.prompts)} prompts registrados`),
          deliveryMetric('Episódios injetados abertos', `${nf(deliveries.opened)} de ${nf(deliveries.injected)}`,
            deliveries.open_rate == null ? 'Nenhum episódio injetado ainda' : `Taxa de abertura: ${dec(deliveries.open_rate * 100, 1)}%`))),
      h('section', { class: 'surface timings-panel' }, h('h2', { text: 'Desempenho por estágio' }),
        timingRows.length ? timingsTable : h('p', { class: 'note', text: 'Nenhuma chamada registrada nas últimas 24 horas.' })));
  }
}


// BEGIN settings-tabs
const CFG_SECTIONS = [
  ['models', 'Modelos'],
  ['agents', 'Agentes'],
  ['pipeline', 'Pipeline'],
  ['extraction', 'Extração'],
  ['recall', 'Recall'],
  ['delivery', 'Entrega'],
  ['prompts', 'Prompts'],
  ['interface', 'Interface'],
  ['import', 'Importação'],
];

/// Setting paths shown on a tab; `meta` is the `meta` object of /api/config.
function settingsSectionPaths(sec, meta) {
  const all = Object.keys(meta);
  const starts = (...pre) => all.filter((p) => pre.some((x) => p.startsWith(x)));
  switch (sec) {
    case 'models': return [...starts('embeddings.', 'chat.'), ...['search_result', 'document'].map((key) => `embedding_prefixes.${key}`)];
    case 'agents': return [...starts('capture.'), 'daemon.capture_timeout_ms'];
    case 'pipeline': return [...starts('pipeline.'), 'extraction.enabled', 'turns.inactivity_secs', 'daemon.sqlite_busy_timeout_ms'];
    case 'extraction': return ['extraction.language', 'extraction.max_input_chars'];
    case 'recall': return starts('recall.');
    case 'delivery': return ['delivery.episode_index_limit', 'delivery.related_enabled', 'delivery.related_limit', 'delivery.related_threshold', 'delivery.token_budget', 'delivery.token_chars', 'delivery.timeout_ms', 'daemon.inject_timeout_ms', 'search.result_limit'];
    case 'interface': return ['ui.port'];
    default: return [];
  }
}
// END settings-tabs

// Closes every open "i" tooltip of the settings screen; one click anywhere else, or Escape, does the same.
function closeTips() {
  for (const tip of document.querySelectorAll('.cfg-tip')) {
    tip.hidden = true;
    tip.previousElementSibling?.setAttribute('aria-expanded', 'false');
  }
}
document.addEventListener('click', closeTips);
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeTips(); });

const HELP = {
  'daemon.inject_timeout_ms': ['Espera do hook de prompt', 'Tempo que o hook do prompt espera o daemon devolver os episódios a injetar.'],
  'daemon.capture_timeout_ms': ['Espera dos hooks de captura', 'Tempo que os hooks assíncronos (início de turno, fim de ferramenta, fim de sessão) esperam o daemon.'],
  'daemon.sqlite_busy_timeout_ms': ['Espera por bloqueio do SQLite', 'Tempo máximo de espera por uma escrita concorrente no banco antes de repetir a operação. Falhas persistentes aguardam o próximo ciclo sem pausar jobs.'],
  'embeddings.base_url': ['URL base'],
  'embeddings.model': ['Modelo', 'Identificador enviado no corpo da requisição (ex.: embeddinggemma-2). Trocar o modelo invalida os vetores já gravados.'],
  'embeddings.timeout_ms': ['Timeout'],
  'embeddings.concurrency': ['Concorrência'],
  'embeddings.retries': ['Tentativas extras', 'Repetições após falha de conexão ou erro transitório (5xx/429).'],
  'embeddings.retry_delay_ms': ['Espera entre tentativas'],
  'chat.base_url': ['URL base'],
  'chat.model': ['Modelo'],
  'chat.timeout_ms': ['Timeout'],
  'chat.concurrency': ['Concorrência'],
  'chat.retries': ['Tentativas extras', 'Repetições se a chamada falhar ou o modelo devolver JSON que não passa no validador.'],
  'chat.retry_delay_ms': ['Espera entre tentativas'],
  'chat.response_format': ['Formato da resposta estruturada', 'json_schema restringe a geração ao schema de cada chamada (campos, tipos e valores permitidos, via gramática do llama.cpp); json_object garante apenas JSON válido.'],
  'chat.extra_body': ['Corpo extra (JSON)', 'Objeto mesclado aos campos de primeiro nível do corpo de /v1/chat/completions (ex.: temperature, chat_template_kwargs). Não pode sobrescrever model, input, messages nem response_format.'],
  'embeddings.extra_body': ['Corpo extra (JSON)', 'Objeto mesclado aos campos de primeiro nível do corpo de /v1/embeddings, para opções do servidor. Não pode sobrescrever model, input, messages nem response_format.'],
  'embeddings.paths': ['Caminhos (JSON)', 'Para APIs compatíveis em outro caminho. Chaves: embeddings e models. Um valor iniciado por / é somado à URL base; uma URL http(s):// é usada como está; {model} vira o modelo. models vazio desativa a verificação de conexão. Ex.: {"embeddings": "/api/llm/v2/embeddings"}.'],
  'embeddings.headers': ['Headers (JSON)', 'Headers HTTP extras. {api_key} no valor vira a chave de API e substitui o Authorization: Bearer padrão. Ex.: {"api-key": "{api_key}"}. Não coloque segredos aqui: use {api_key}.'],
  'chat.paths': ['Caminhos (JSON)', 'Para APIs compatíveis em outro caminho. Chaves: chat e models. Um valor iniciado por / é somado à URL base; uma URL http(s):// é usada como está; {model} vira o modelo. models vazio desativa a verificação de conexão. Ex. (Azure): {"chat": "/openai/deployments/{model}/chat/completions?api-version=2024-10-21", "models": ""}.'],
  'chat.headers': ['Headers (JSON)', 'Headers HTTP extras. {api_key} no valor vira a chave de API e substitui o Authorization: Bearer padrão. Ex. (Azure): {"api-key": "{api_key}"}. Não coloque segredos aqui: use {api_key}.'],
  'capture.claude_code_path': ['Diretório do Claude Code'],
  'capture.codex_path': ['Diretório do Codex'],
  'capture.opencode_path': ['Diretório do opencode'],
  'capture.antigravity_path': ['Diretório do Antigravity'],
  'capture.ignore_paths': ['Projetos ignorados', 'Caminhos ou padrões glob de projetos cujas sessões não são capturadas (além dos arquivos .menvaneignore).'],
  'capture.redact_patterns': ['Padrões de redação', 'Expressões regulares aplicadas ao conteúdo das mensagens; o que casar vira [REDACTED].'],
  'capture.max_tool_output_chars': ['Teto da saída de ferramenta', 'Caracteres preservados da saída de cada ferramenta na captura; o excesso é truncado.'],
  'capture.ignored_codex_subagent_kinds': ['Tipos de subagente do Codex ignorados', 'Subagentes do Codex deste tipo (ex.: guardian) são descartados da captura.'],
  'capture.ignored_user_input_prefixes': ['Mensagens que não são do usuário', 'Se a mensagem começar com um destes prefixos (ignorando espaços e quebras de linha iniciais), ela não gera embedding, injeção nem linha em "Atividade", e não abre turno. Cobre injeções de harness, devoluções de subagentes e notificações.'],
  'capture.injection_markers': ['Marcadores de injeção do Menvane', 'Pares de tags que delimitam o bloco injetado pelo Menvane. São removidos antes de gravar o evento, para o episódio injetado não voltar como fato novo (feedback loop).'],
  'capture.harness_markers': ['Marcadores de harness', 'Pares de tags com metadados internos de harnesses (ex.: <system-reminder>, <environment_context>), removidos antes de gravar o evento.'],
  'capture.standalone_markers': ['Marcadores avulsos', 'Trechos literais removidos do texto capturado.'],
  'capture.types.user_input': ['Pedidos do usuário'],
  'capture.types.reasoning': ['Raciocínio'],
  'capture.types.response': ['Respostas'],
  'capture.types.tool_call': ['Chamadas de ferramenta'],
  'capture.types.tool_output': ['Saídas de ferramenta'],
  'capture.types.compaction': ['Compactação de contexto'],
  'capture.types.subagent_start': ['Início de subagente'],
  'capture.types.session_end': ['Fim de sessão'],
  'turns.inactivity_secs': ['Inatividade que fecha o turno'],
  'pipeline.enabled': ['Pipeline ativo', 'Chave principal dos estágios em segundo plano: encadeamento, extração e indexação.'],
  'extraction.enabled': ['Extração ativa', 'Liga o encadeamento, a extração e a indexação dos turnos. Desligada, os turnos aguardam na fila.'],
  'pipeline.concurrency': ['Concorrência da extração'],
  'pipeline.import_priority': ['Prioridade de importação', 'Peso de agendamento dos turnos vindos da importação do histórico.'],
  'pipeline.live_priority': ['Prioridade ao vivo', 'Peso de agendamento dos turnos capturados durante o uso.'],
  'pipeline.poll_interval_ms': ['Intervalo de consulta da fila', 'Frequência com que os trabalhadores consultam o SQLite atrás de jobs.'],
  'pipeline.retry_interval_ms': ['Espera para reprocessar'],
  'pipeline.max_attempts': ['Tentativas por turno', 'Falhas de conteúdo (episódio inválido ou JSON inválido) toleradas antes de o turno ir para revisão. Falhas de infraestrutura (gateway fora, HTTP 4xx/5xx, timeout) só pausam o job e não contam.'],
  'pipeline.max_infra_attempts': ['Falhas de infraestrutura por turno', 'Quando uma chamada ao modelo falha por infraestrutura (HTTP 4xx/5xx, timeout, conexão), o sistema consulta o servidor sem inferência (GET /v1/models). Se o servidor está fora do ar ou o modelo não está carregado, a falha é GLOBAL: o job só pausa e nunca é contado, então uma queda longa do llama nunca manda turnos para revisão. Se o servidor está saudável e o job ainda assim falha, a falha é ESPECÍFICA DO TURNO (por exemplo, uma entrada que sempre estoura o tempo): cada ocorrência conta, e ao chegar neste limite o turno vai para revisão.'],
  'pipeline.job_preview_events': ['Eventos no resumo da falha', 'Quantos eventos a tela Revisão mostra no resumo de "Falha de processamento".'],
  'pipeline.job_preview_chars': ['Caracteres por trecho', 'Máximo de caracteres de cada trecho no resumo de "Falha de processamento".'],
  'extraction.max_input_chars': ['Entrada máxima da extração', 'Teto de caracteres enviados ao LLM de extração por episódio. Nada é descartado: só comandos e saídas longos (mais de 1.500 caracteres) perdem o miolo, com uma marca dizendo quanto foi omitido. Acima do teto a extração falha e o turno vai para revisão, em vez de ser cortado em silêncio. Ajuste conforme a janela de contexto do modelo.'],
  'extraction.language': ['Idioma dos episódios', 'Idioma em que o modelo escreve título, objetivo, resumo e corpo dos episódios. Vale para as próximas extrações; os episódios já gerados não mudam. Código, caminhos, comandos e erros ficam como estão.'],
  'recall.candidates': ['Candidatos por busca', 'Quantos episódios de cada lista (sentido e termo exato) entram na combinação do recall. Vale para a injeção por prompt e para a busca.'],
  'recall.rrf_k': ['Constante do RRF', 'Suaviza a combinação das posições: cada lista soma 1/(k + posição). Valores maiores dão menos diferença entre as primeiras posições.'],
  'recall.project_boost': ['Reforço do projeto', 'Somado à nota de um episódio do mesmo projeto. É um desempate, não um filtro: um episódio de outro projeto que casa muito melhor ainda vence.'],
  'recall.host_boost': ['Reforço do host', 'Somado à nota de um episódio gravado na mesma máquina.'],
  'recall.section_max_chars': ['Tamanho da seção indexada', 'Caracteres de cada seção do corpo que viram um vetor. Vale para os episódios indexados a partir da mudança.'],
  'recall.query_max_chars': ['Tamanho da consulta', 'Caracteres do prompt (ou da busca) usados na consulta de recall; o excedente é descartado.'],
  'delivery.related_enabled': ['Injeção por prompt ativa', 'Liga a injeção de episódios relacionados a cada prompt. Desligada, o prompt não gera embedding nem registro de atividade; o índice do início da sessão continua sendo entregue.'],
  'delivery.related_threshold': ['Limiar da injeção por prompt', 'Similaridade mínima entre o prompt e o objetivo ou uma seção de um episódio para ele ser injetado a cada prompt. Mais alto injeta menos, com mais precisão.'],
  'delivery.related_limit': ['Episódios por prompt'],
  'delivery.token_budget': ['Orçamento de tokens', 'Tokens reservados ao índice de episódios injetado no início da sessão. Os episódios que não cabem saem inteiros (nunca cortados ao meio).'],
  'delivery.timeout_ms': ['Timeout da entrega', 'Tempo máximo para o embedding da consulta na injeção por prompt e nas buscas (MCP e CLI). Estourado, o prompt segue sem episódio injetado.'],
  'delivery.episode_index_limit': ['Episódios do índice de sessão'],
  'delivery.token_chars': ['Caracteres por token', 'Fator aproximado de conversão usado para checar o orçamento de tokens.'],
  'search.result_limit': ['Resultados da busca'],
  'ui.port': ['Porta da interface', 'Porta TCP em 127.0.0.1 onde esta interface escuta. O valor 0 desliga a interface no daemon.'],
  'embedding_prefixes.search_result': ['search_result', 'Consulta da busca de episódios (MCP e CLI) e da injeção por prompt, assimétrico.'],
  'embedding_prefixes.document': ['document', 'Formato dos episódios indexados. Precisa conter {title} e {text}.'],
};

const PREFIX_TASKS = ['search_result'];
const AGENT_PATH = { 'claude-code': 'capture.claude_code_path', codex: 'capture.codex_path', opencode: 'capture.opencode_path', antigravity: 'capture.antigravity_path' };

const clone = (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v)));
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const getIn = (obj, path) => path.split('.').reduce((o, k) => (o == null ? undefined : o[k]), obj);
function setIn(obj, path, value) {
  const parts = path.split('.');
  let o = obj;
  for (const k of parts.slice(0, -1)) {
    if (o[k] == null || typeof o[k] !== 'object') o[k] = {};
    o = o[k];
  }
  o[parts[parts.length - 1]] = value;
}

function humanValue(path, v) {
  if (typeof v !== 'number' || Number.isNaN(v)) return '';
  if (path.endsWith('_ms')) {
    if (v < 1000) return `${nf(v)} ms`;
    return v < 60000 ? `${(v / 1000).toLocaleString('pt-BR')} s` : formatSecs(v / 1000);
  }
  if (path.endsWith('_secs')) return v < 60 ? `${nf(v)} s` : formatSecs(v);
  if (path.endsWith('_days')) return `${nf(v)} ${v === 1 ? 'dia' : 'dias'}`;
  if (path.endsWith('_micros')) return `= ${(v / 1e6).toLocaleString('pt-BR', { maximumFractionDigits: 6 })}`;
  return '';
}

const fmtVal = (path, v) => {
  if (Array.isArray(v)) return v.length ? `${v.length} item(ns)` : 'vazio';
  if (typeof v === 'boolean') return v ? 'ligado' : 'desligado';
  if (v && typeof v === 'object') return Object.keys(v).length ? 'definido' : 'vazio';
  if (v === '' || v == null) return 'vazio';
  if (typeof v === 'number' && !Number.isInteger(v)) return dec(v, 2);
  return typeof v === 'number' ? nf(v) : String(v);
};

class SettingsPage {
  constructor(param) {
    this.section = CFG_SECTIONS.some(([id]) => id === param) ? param : 'models';
    this.data = null; // última resposta de /api/config
    this.draft = null;
    this.keys = { embeddings: '', chat: '' }; // chaves digitadas (somente escrita)
    this.removeKey = { embeddings: false, chat: false };
    this.jsonText = {};
    this.jsonError = {};
    this.serverErrors = {};
    this.refreshers = [];
    this.checks = {};
    this.checking = {};
    this.lastVector = null;
    this.integrations = null;
    this.prompts = null;
    this.promptDraft = {};
    this.promptName = 'extraction';
    this.promptBusy = false;
    this.toastText = '';
    this.el = h('div', { class: 'page cfg-page' });
    this.onKey = (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's' && this.data) {
        e.preventDefault();
        if (this.section === 'prompts') this.savePrompt();
        else this.save(this.section);
      }
    };
    this.onUnload = (e) => {
      if (this.anyDirty()) {
        e.preventDefault();
        e.returnValue = '';
      }
    };
  }

  async mount() {
    document.addEventListener('keydown', this.onKey);
    window.addEventListener('beforeunload', this.onUnload);
    await this.reload();
  }

  unmount() {
    document.removeEventListener('keydown', this.onKey);
    window.removeEventListener('beforeunload', this.onUnload);
    if (this.importPanel) this.importPanel.unmount();
  }

  async reload() {
    try {
      const [cfg, models, integrations, prompts] = await Promise.all([
        api('/api/config'),
        api('/api/models').catch(() => null),
        api('/api/integrations').catch(() => []),
        api('/api/prompts').catch(() => []),
      ]);
      this.data = cfg;
      this.draft = clone(cfg.config);
      this.lastVector = models && models.embeddings ? models.embeddings.last_vector : null;
      this.integrations = integrations;
      this.setPrompts(prompts.filter((prompt) => ['chain', 'extraction', 'delivery_episodes', 'delivery_related'].includes(prompt.name)));
      this.render();
    } catch (e) {
      this.el.replaceChildren(h('p', { class: 'error', text: `Erro ao carregar a configuração: ${e.message}` }));
    }
  }

  setPrompts(list) {
    this.prompts = list;
    for (const p of list) this.promptDraft[p.name] = p.content;
  }

  go(param) {
    const next = CFG_SECTIONS.some(([id]) => id === param) ? param : 'models';
    if (next === this.section && this.data) return;
    if (this.section === 'import' && next !== 'import' && this.importPanel) {
      this.importPanel.unmount();
    }
    this.section = next;
    if (this.data) this.render();
  }


  meta(path) { return (this.data.meta || {})[path] || {}; }
  def(path) { return getIn(this.data.defaults, path); }
  saved(path) { return getIn(this.data.config, path); }
  val(path) { return getIn(this.draft, path); }

  sectionPaths(sec) {
    return settingsSectionPaths(sec, this.data.meta);
  }

  changedPaths(sec) {
    const paths = this.sectionPaths(sec).filter((p) => !same(this.val(p), this.saved(p)));
    return paths;
  }

  keyChanged(sec) {
    if (sec !== 'models') return [];
    return ['embeddings', 'chat'].filter((e) => this.keys[e] || this.removeKey[e]);
  }

  sectionDirty(sec) {
    if (!this.data) return false;
    if (sec === 'prompts') return (this.prompts || []).some((p) => this.promptDraft[p.name] !== p.content);
    return this.changedPaths(sec).length > 0 || this.keyChanged(sec).length > 0;
  }

  anyDirty() { return CFG_SECTIONS.some(([id]) => this.sectionDirty(id)); }
  dirty() { return this.anyDirty(); }

  clientError(path) {
    const m = this.meta(path);
    const v = this.val(path);
    if (m.kind === 'int' || m.kind === 'float') {
      if (v === null || v === undefined || Number.isNaN(v)) return 'Informe um número.';
      if (m.kind === 'int' && !Number.isInteger(v)) return 'Use um número inteiro.';
      if (m.min !== null && m.min !== undefined && v < m.min) return `O mínimo é ${nf(m.min)}.`;
      if (m.max !== null && m.max !== undefined && v > m.max) return `O máximo é ${nf(m.max)}.`;
    }
    if (m.kind === 'string' && path.endsWith('.base_url') && v && !/^https?:\/\//.test(v)) return 'Comece com http:// ou https://.';
    if (path === 'embedding_prefixes.document') {
      if (!v || !v.includes('{title}') || !v.includes('{text}')) return 'Precisa conter {title} e {text}.';
    } else if (path.startsWith('embedding_prefixes.') && !String(v || '').trim()) return 'Não pode ficar vazio.';
    if (this.jsonError[path]) return this.jsonError[path];
    if (m.kind === 'list' && Array.isArray(v)) {
      if (v.some((x) => !String(x).trim())) return 'Não pode haver itens vazios.';
      if (path.endsWith('_markers') && path !== 'capture.standalone_markers' && v.length % 2) return 'Use pares de abertura e fechamento.';
    }
    return null;
  }

  crossErrors() {
    const out = {};
    const v = (p) => this.val(p);
    for (const ep of ['embeddings', 'chat']) {
      const url = String(v(`${ep}.base_url`) || '').trim();
      const model = String(v(`${ep}.model`) || '').trim();
      if (!url !== !model) out[url ? `${ep}.model` : `${ep}.base_url`] = 'Informe URL base e modelo juntos (ou deixe os dois vazios).';
    }
    for (const k of ['embeddings.extra_body', 'chat.extra_body']) {
      const body = v(k) || {};
      for (const bad of ['model', 'input', 'messages', 'response_format']) if (bad in body) out[k] = `Não pode sobrescrever "${bad}".`;
    }
    return out;
  }

  errorFor(path) {
    return this.serverErrors[path] || this.clientError(path) || this.crossErrors()[path] || null;
  }

  sectionErrors(sec) {
    const cross = this.crossErrors();
    return this.sectionPaths(sec).filter((p) => this.serverErrors[p] || this.clientError(p) || cross[p]);
  }

  set(path, value) {
    setIn(this.draft, path, value);
    delete this.serverErrors[path];
    this.refreshAll();
  }

  refreshAll() {
    for (const fn of this.refreshers) fn();
  }

  // ------------------------------------------------------------ montagem

  render() {
    const nav = h('nav', { class: 'cfg-nav', 'aria-label': 'Seções de configuração' },
      ...CFG_SECTIONS.map(([id, label]) => {
        const a = h('a', { href: `#/settings/${id}`, 'data-sec': id, class: 'cfg-nav-item' }, label, h('span', { class: 'cfg-dot', title: 'Alterações não salvas', hidden: true }));
        if (id === this.section) a.setAttribute('aria-current', 'true');
        return a;
      }),
    );
    this.nav = nav;
    this.body = h('div', { class: 'cfg-body' });
    this.el.replaceChildren(
      h('div', { class: 'page-head' }, h('div', null, h('h1', { text: 'Configurações' }),
        h('p', { class: 'sub', text: 'As configurações ficam no banco de dados do Menvane e valem na hora, sem reiniciar o daemon. Só o que difere do padrão é gravado.' }))),
      h('div', { class: 'cfg-layout' }, nav, this.body),
      h('div', { class: 'cfg-toast', role: 'status', 'aria-live': 'polite' }),
    );
    this.renderBody();
  }

  toast(text) {
    const el = this.el.querySelector('.cfg-toast');
    if (!el) return;
    el.textContent = text;
    el.classList.add('show');
    clearTimeout(this.toastTimer);
    this.toastTimer = setTimeout(() => el.classList.remove('show'), 4500);
  }

  renderBody() {
    const view = document.getElementById('view');
    const top = view ? view.scrollTop : 0;
    this.refreshers = [];
    this.nav.querySelectorAll('.cfg-nav-item').forEach((a) => {
      if (a.dataset.sec === this.section) a.setAttribute('aria-current', 'true');
      else a.removeAttribute('aria-current');
    });
    const builders = {
      models: () => this.secModels(),
      agents: () => this.secAgents(),
      pipeline: () => this.secPipeline(),
      extraction: () => this.secExtraction(),
      recall: () => this.secRecall(),
      delivery: () => this.secDelivery(),
      prompts: () => this.secPrompts(),
      interface: () => this.secInterface(),
      import: () => this.secImport(),
    };
    const content = builders[this.section]();
    this.body.replaceChildren(...content);
    if (this.section !== 'prompts' && this.section !== 'import') this.body.append(this.footer(this.section));
    this.refreshers.push(() => this.refreshNav());
    this.refreshAll();
    if (view) view.scrollTop = top;
  }

  refreshNav() {
    this.nav.querySelectorAll('.cfg-nav-item').forEach((a) => {
      a.querySelector('.cfg-dot').hidden = !this.sectionDirty(a.dataset.sec);
    });
  }

  footer(sec) {
    const count = h('span', { class: 'cfg-count' });
    const err = h('span', { class: 'cfg-foot-err' });
    const save = h('button', { class: 'btn primary', type: 'button', text: 'Salvar', onClick: () => this.save(sec) });
    const discard = h('button', { class: 'btn', type: 'button', text: 'Descartar alterações', onClick: () => this.discard(sec) });
    this.refreshers.push(() => {
      const n = this.changedPaths(sec).length + this.keyChanged(sec).length;
      const errs = this.sectionErrors(sec);
      count.textContent = n ? `${n} ${n === 1 ? 'alteração não salva' : 'alterações não salvas'}` : 'Nada a salvar';
      err.textContent = errs.length ? `${errs.length} ${errs.length === 1 ? 'campo precisa' : 'campos precisam'} de correção` : '';
      save.disabled = !n || errs.length > 0;
      discard.disabled = !n;
    });
    return h('div', { class: 'cfg-footer' }, h('div', { class: 'cfg-foot-info' }, count, err), h('div', { class: 'cfg-foot-actions' }, discard, save));
  }

  discard(sec) {
    for (const p of this.sectionPaths(sec)) setIn(this.draft, p, clone(this.saved(p)));
    if (sec === 'models') {
      this.keys = { embeddings: '', chat: '' };
      this.removeKey = { embeddings: false, chat: false };
      this.jsonText = {};
      this.jsonError = {};
    }
    this.serverErrors = {};
    this.renderBody();
  }

  async save(sec) {
    if (!this.sectionDirty(sec) || this.sectionErrors(sec).length) return;
    const patch = {};
    for (const p of this.changedPaths(sec)) setIn(patch, p, clone(this.val(p)));
    for (const ep of this.keyChanged(sec)) {
      if (this.removeKey[ep]) setIn(patch, `${ep}.api_key`, null);
      else setIn(patch, `${ep}.api_key`, this.keys[ep]);
    }
    try {
      const res = await api('/api/config', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(patch) });
      const changed = res.changed || [];
      this.data = res;
      for (const p of this.sectionPaths(sec)) setIn(this.draft, p, clone(this.saved(p)));
      if (sec === 'models') {
        this.keys = { embeddings: '', chat: '' };
        this.removeKey = { embeddings: false, chat: false };
        this.jsonText = {};
      }
      this.serverErrors = {};
      this.toast(changed.includes('ui.port')
        ? `Salvo. A interface passa a responder na porta ${res.config.ui.port}; rode "menvane connect" de novo nos agentes para atualizar a URL do MCP.`
        : 'Salvo. As mudanças já estão valendo.');
      this.renderBody();
    } catch (e) {
      if (e.fields) {
        this.serverErrors = e.fields;
        this.toast(e.fields._ ? e.fields._ : 'O servidor recusou alguns valores. Corrija os campos marcados.');
        this.refreshAll();
        const first = this.body.querySelector('.cfg-field.has-error');
        if (first) first.scrollIntoView({ block: 'center' });
      } else {
        this.toast(`Erro ao salvar: ${e.message}`);
      }
    }
  }

  canLeave() {
    if (!this.anyDirty()) return true;
    return confirm('Há alterações não salvas em Configurações. Sair e descartá-las?');
  }

  // ------------------------------------------------------------ fields and controls

  infoTip(text) {
    const tip = h('span', { class: 'cfg-tip', role: 'tooltip', hidden: true, text });
    const btn = h('button', { class: 'cfg-info', type: 'button', 'aria-label': 'Mais informações', 'aria-expanded': 'false', text: 'i',
      onClick: (e) => {
        e.stopPropagation();
        const open = tip.hidden;
        closeTips();
        tip.hidden = !open;
        btn.setAttribute('aria-expanded', String(open));
      } });
    return h('span', { class: 'cfg-info-wrap' }, btn, tip);
  }

  field(path, control, opts = {}) {
    const [label, role] = HELP[path] || [path, ''];
    const changedPill = h('span', { class: 'cfg-modified', hidden: true });
    const err = h('p', { class: 'cfg-error', role: 'alert' });
    const live = h('p', { class: 'cfg-live' });
    const root = h('div', { class: `cfg-field${opts.wide ? ' wide' : ''}`, 'data-path': path },
      h('div', { class: 'cfg-field-head' },
        h('span', { class: 'cfg-label', text: opts.label || label }),
        role ? this.infoTip(role) : null,
        changedPill),
      h('div', { class: 'cfg-field-ctl' }, control, opts.extra || null, live, err),
    );
    this.refreshers.push(() => {
      const v = this.val(path);
      const d = this.def(path);
      changedPill.hidden = same(v, d);
      changedPill.textContent = `modificado · padrão: ${opts.fmtDefault ? opts.fmtDefault(d) : fmtVal(path, d)}`;
      const e = this.errorFor(path);
      err.textContent = e || '';
      root.classList.toggle('has-error', !!e);
      if (opts.live) live.textContent = opts.live(v) || '';
    });
    return root;
  }

  numberControl(path, opts = {}) {
    const m = this.meta(path);
    const input = h('input', {
      class: 'field cfg-num mono', type: 'number', inputmode: 'decimal', id: `f-${path}`,
      step: opts.step || (m.kind === 'int' ? 1 : 'any'), min: m.min ?? null, max: m.max ?? null,
      value: this.val(path) ?? '', 'aria-label': (HELP[path] || [path])[0],
      onInput: (e) => {
        const raw = e.target.value;
        this.set(path, raw === '' ? null : Number(raw));
      },
    });
    const hint = h('span', { class: 'cfg-unit' });
    this.refreshers.push(() => { hint.textContent = humanValue(path, this.val(path)); });
    return h('div', { class: 'cfg-inline' }, input, hint);
  }

  textControl(path, opts = {}) {
    return h('input', {
      class: `field cfg-text${opts.mono === false ? '' : ' mono'}`, type: 'text', id: `f-${path}`, value: this.val(path) ?? '',
      placeholder: opts.placeholder || null, spellcheck: 'false', autocomplete: 'off', 'aria-label': (HELP[path] || [path])[0],
      onInput: (e) => this.set(path, e.target.value),
    });
  }

  selectControl(path) {
    const options = this.meta(path).choices || [];
    const select = h('select', { class: 'field cfg-text mono', id: `f-${path}`, 'aria-label': (HELP[path] || [path])[0], onChange: (e) => this.set(path, e.target.value) },
      ...options.map((o) => h('option', { value: o, text: o })));
    select.value = this.val(path) ?? options[0] ?? '';
    this.refreshers.push(() => { select.value = this.val(path) ?? options[0] ?? ''; });
    return select;
  }

  switchControl(path, text) {
    const cb = h('input', { type: 'checkbox', 'aria-label': text, checked: !!this.val(path), onChange: (e) => this.set(path, e.target.checked) });
    const label = h('label', { class: 'cfg-switch' }, cb, h('span', { class: 'cfg-switch-ui', 'aria-hidden': 'true' }), h('span', { class: 'cfg-switch-text', text }));
    this.refreshers.push(() => { cb.checked = !!this.val(path); });
    return label;
  }

  chipsControl(path, opts = {}) {
    const wrap = h('div', { class: 'cfg-chips' });
    const draw = () => {
      const list = this.val(path) || [];
      const chips = list.map((item, i) => h('span', { class: 'cfg-chip' },
        h('span', { class: 'mono', text: item }),
        h('button', { type: 'button', class: 'cfg-chip-x', 'aria-label': `Remover ${item}`, title: 'Remover', text: '×', onClick: () => { this.set(path, list.filter((_, j) => j !== i)); draw(); } })));
      const input = h('input', {
        class: 'field cfg-chip-input mono', type: 'text', placeholder: opts.placeholder || 'Adicionar e pressionar Enter', 'aria-label': `Adicionar a ${(HELP[path] || [path])[0]}`,
        onKeydown: (e) => {
          if (e.key === 'Enter' && e.target.value.trim()) {
            e.preventDefault();
            this.set(path, [...list, e.target.value.trim()]);
            draw();
            wrap.querySelector('input').focus();
          } else if (e.key === 'Backspace' && !e.target.value && list.length) {
            this.set(path, list.slice(0, -1));
            draw();
            wrap.querySelector('input').focus();
          }
        },
      });
      wrap.replaceChildren(...chips, input);
    };
    draw();
    return wrap;
  }

  /** Marcadores em pares abertura/fechamento. */
  pairsControl(path) {
    const wrap = h('div', { class: 'cfg-pairs' });
    const draw = () => {
      const list = this.val(path) || [];
      const rows = [];
      for (let i = 0; i < list.length; i += 2) {
        rows.push(h('div', { class: 'cfg-pair' },
          h('span', { class: 'cfg-chip' }, h('span', { class: 'mono', text: list[i] }), h('span', { class: 'cfg-pair-sep', text: '…' }), h('span', { class: 'mono', text: list[i + 1] ?? '?' }),
            h('button', { type: 'button', class: 'cfg-chip-x', 'aria-label': `Remover par ${list[i]}`, title: 'Remover o par', text: '×', onClick: () => { this.set(path, list.filter((_, j) => j !== i && j !== i + 1)); draw(); } }))));
      }
      const open = h('input', { class: 'field mono', type: 'text', placeholder: '<abertura>', 'aria-label': 'Marcador de abertura' });
      const close = h('input', { class: 'field mono', type: 'text', placeholder: '</fechamento>', 'aria-label': 'Marcador de fechamento' });
      const add = () => {
        if (!open.value.trim() || !close.value.trim()) return;
        this.set(path, [...list, open.value.trim(), close.value.trim()]);
        draw();
        wrap.querySelector('input').focus();
      };
      [open, close].forEach((i) => i.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); add(); } }));
      wrap.replaceChildren(h('div', { class: 'cfg-chips' }, ...rows), h('div', { class: 'cfg-pair-add' }, open, close, h('button', { class: 'btn small', type: 'button', text: 'Adicionar par', onClick: add })));
    };
    draw();
    return wrap;
  }

  rowsControl(path, opts = {}) {
    const wrap = h('div', { class: 'cfg-rows' });
    const draw = () => {
      const list = this.val(path) || [];
      const rows = list.map((item, i) => h('div', { class: 'cfg-row' },
        h('input', { class: 'field mono', type: 'text', value: item, spellcheck: 'false', 'aria-label': `${(HELP[path] || [path])[0]} ${i + 1}`, onInput: (e) => { const next = [...(this.val(path) || [])]; next[i] = e.target.value; this.set(path, next); } }),
        h('button', { class: 'btn small danger', type: 'button', text: 'Remover', onClick: () => { this.set(path, list.filter((_, j) => j !== i)); draw(); } })));
      const empty = list.length ? null : h('p', { class: 'note', text: opts.empty || 'Nenhum item.' });
      wrap.replaceChildren(...[empty].filter(Boolean), ...rows, h('button', { class: 'btn small', type: 'button', text: opts.add || 'Adicionar', onClick: () => { this.set(path, [...(this.val(path) || []), '']); draw(); wrap.querySelectorAll('input')[list.length].focus(); } }));
    };
    draw();
    return wrap;
  }

  jsonControl(path) {
    const text = this.jsonText[path] ?? JSON.stringify(this.val(path) || {}, null, 2);
    const area = h('textarea', {
      class: 'field cfg-json mono', rows: 4, spellcheck: 'false', 'aria-label': (HELP[path] || [path])[0], value: text,
      onInput: (e) => {
        this.jsonText[path] = e.target.value;
        try {
          const parsed = e.target.value.trim() ? JSON.parse(e.target.value) : {};
          if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('Use um objeto JSON, como {"temperature": 0.2}.');
          delete this.jsonError[path];
          this.set(path, parsed);
        } catch (err) {
          this.jsonError[path] = `JSON inválido: ${err.message}`;
          this.refreshAll();
        }
      },
    });
    return area;
  }

  // Consecutive compact fields are laid out two per row; wide fields and other blocks keep the full width.
  panel(title, sub, ...children) {
    const compact = (n) => n && n.classList && n.classList.contains('cfg-field') && !n.classList.contains('wide');
    const body = [];
    for (const child of children.flat().filter(Boolean)) {
      const last = body[body.length - 1];
      if (compact(child) && last && last.classList.contains('cfg-grid2')) last.append(child);
      else if (compact(child)) body.push(h('div', { class: 'cfg-grid2' }, child));
      else body.push(child);
    }
    return h('section', { class: 'surface cfg-panel' }, h('div', { class: 'cfg-panel-head' }, h('h2', { text: title }), sub ? h('p', { class: 'note', text: sub }) : null), ...body);
  }

  callout(kind, ...kids) {
    return h('div', { class: `cfg-callout ${kind}`, role: kind === 'warn' ? 'note' : null }, ...kids);
  }

  // ------------------------------------------------------------ Modelos

  secModels() {
    const endpoint = (ep, title, sub) => {
      const status = h('div', { class: 'cfg-check-out', 'aria-live': 'polite' });
      const drawStatus = () => status.replaceChildren(...this.checkRows(ep));
      const keyState = this.data.config[ep].has_key;
      const keyInput = h('input', {
        class: 'field cfg-text mono', type: 'password', autocomplete: 'new-password', spellcheck: 'false',
        placeholder: keyState ? '•••••••• (chave salva — deixe vazio para manter)' : 'Sem chave (instâncias locais não precisam)',
        'aria-label': `Chave de API de ${title}`, value: this.keys[ep],
        onInput: (e) => { this.keys[ep] = e.target.value; if (e.target.value) this.removeKey[ep] = false; this.refreshAll(); },
      });
      const removeBtn = h('button', { class: 'btn small danger', type: 'button', text: 'Remover chave', hidden: !keyState, onClick: () => { this.removeKey[ep] = !this.removeKey[ep]; this.keys[ep] = ''; keyInput.value = ''; this.refreshAll(); } });
      const keyNote = h('p', { class: 'note' });
      this.refreshers.push(() => {
        removeBtn.textContent = this.removeKey[ep] ? 'Desfazer remoção' : 'Remover chave';
        keyNote.textContent = this.removeKey[ep] ? 'A chave salva será apagada ao salvar.' : keyState ? 'Há uma chave salva. Ela nunca é exibida; digite outra para substituí-la.' : 'Enviada como Authorization: Bearer, ou no header que usar {api_key}. Só é gravada no banco de dados do Menvane.';
      });
      const checkBtn = h('button', {
        class: 'btn accent', type: 'button', text: 'Verificar conexão',
        onClick: async (e) => { e.currentTarget.disabled = true; await this.check(ep); drawStatus(); e.currentTarget.disabled = false; },
      });
      drawStatus();
      return this.panel(title, sub,
        this.field(`${ep}.base_url`, this.textControl(`${ep}.base_url`, { placeholder: 'http://127.0.0.1:8080' })),
        this.field(`${ep}.model`, this.textControl(`${ep}.model`, { placeholder: ep === 'chat' ? 'nome do modelo de chat' : 'embeddinggemma-2' })),
        h('div', { class: 'cfg-field wide' }, h('div', { class: 'cfg-field-head' }, h('span', { class: 'cfg-label', text: 'Chave de API' }), this.infoTip('Somente escrita: o servidor nunca devolve a chave.')),
          h('div', { class: 'cfg-field-ctl' }, h('div', { class: 'cfg-inline' }, keyInput, removeBtn), keyNote)),
        h('div', { class: 'cfg-grid2' },
          this.field(`${ep}.timeout_ms`, this.numberControl(`${ep}.timeout_ms`)),
          this.field(`${ep}.concurrency`, this.numberControl(`${ep}.concurrency`)),
          this.field(`${ep}.retries`, this.numberControl(`${ep}.retries`)),
          this.field(`${ep}.retry_delay_ms`, this.numberControl(`${ep}.retry_delay_ms`)),
        ),
        ep === 'chat' ? this.field('chat.response_format', this.selectControl('chat.response_format')) : null,
        this.field(`${ep}.extra_body`, this.jsonControl(`${ep}.extra_body`), { wide: true }),
        this.field(`${ep}.paths`, this.jsonControl(`${ep}.paths`), { wide: true }),
        this.field(`${ep}.headers`, this.jsonControl(`${ep}.headers`), { wide: true }),
        h('div', { class: 'cfg-check' },
          h('div', { class: 'cfg-check-row' }, checkBtn, h('span', { class: 'note', text: 'Usa os valores do formulário (mesmo sem salvar). Só consulta a listagem de modelos (GET /v1/models ou paths.models); nenhuma inferência é executada.' })),
          status),
      );
    };
    const prefixRows = PREFIX_TASKS.map((task) => {
      const path = `embedding_prefixes.${task}`;
      return this.prefixRow(path, task);
    });
    const docRow = this.prefixRow('embedding_prefixes.document', 'document');
    const dim = this.lastVector ? `Última dimensão de vetor gravada: ${nf(this.lastVector.dimension)} (${this.lastVector.model}).` : 'Nenhum vetor gravado ainda.';
    return [
      endpoint('embeddings', 'Embeddings (EmbeddingGemma 2)', `Gera os vetores de busca e de indexação dos episódios. ${dim} Trocar o modelo invalida os vetores já gravados.`),
      endpoint('chat', 'Chat (episódios)', 'Modelo que extrai os episódios e decide a continuidade dos turnos.'),
      this.panel('Prefixos de tarefa dos embeddings', 'O EmbeddingGemma 2 espera um prefixo diferente conforme a finalidade. Prefixos assimétricos marcam consultas; os simétricos valem para os dois lados da comparação. Mudar um prefixo muda os vetores já gravados.',
        h('div', { class: 'cfg-prefixes', role: 'table', 'aria-label': 'Prefixos de embedding' },
          h('div', { class: 'cfg-prefix-head', role: 'row' }, h('span', { text: 'Tarefa' }), h('span', { text: 'Prefixo enviado' })),
          ...prefixRows, docRow)),
    ];
  }

  prefixRow(path, task) {
    const [, role] = HELP[path];
    const input = h('input', { class: 'field mono', type: 'text', value: this.val(path), spellcheck: 'false', 'aria-label': `Prefixo ${task}`, onInput: (e) => this.set(path, e.target.value) });
    const err = h('p', { class: 'cfg-error' });
    const mod = h('span', { class: 'cfg-modified', hidden: true });
    this.refreshers.push(() => {
      mod.hidden = same(this.val(path), this.def(path));
      mod.textContent = `modificado · padrão: ${this.def(path)}`;
      err.textContent = this.errorFor(path) || '';
    });
    return h('div', { class: 'cfg-prefix', role: 'row' },
      h('div', { class: 'cfg-prefix-name', role: 'cell' }, h('span', { class: 'mono', text: task }), role ? this.infoTip(role) : null),
      h('div', { class: 'cfg-prefix-val', role: 'cell' }, input, mod, err));
  }

  async check(ep) {
    const draftEp = this.draft[ep];
    this.checking[ep] = true;
    try {
      const res = await post('/api/models/check', {
        endpoint: ep,
        draft: { base_url: draftEp.base_url, model: draftEp.model, timeout_ms: draftEp.timeout_ms, paths: draftEp.paths, headers: draftEp.headers, api_key: this.keys[ep], clear_key: this.removeKey[ep] },
      });
      this.checks[ep] = res[ep];
    } catch (e) {
      this.checks[ep] = { error: e.message, unreachable: true };
    }
    this.checking[ep] = false;
  }

  checkRows(ep) {
    const c = this.checks[ep];
    if (!c) return [h('span', { class: 'pill', text: 'Não verificada' })];
    if (!c.reachable) return [h('span', { class: 'pill danger', text: 'Inalcançável' }), h('div', { class: 'error-box', text: c.error || 'Sem resposta' })];
    return [
      h('span', { class: 'pill ok', text: `Alcançável · ${c.latency_ms} ms` }),
      h('span', { class: `pill ${c.model_listed ? 'ok' : 'danger'}`, text: c.model_listed ? 'Modelo listado' : 'Modelo não listado' }),
      c.model_status ? h('span', { class: `pill ${c.model_status === 'loaded' ? 'ok' : ''}`, text: c.model_status === 'loaded' ? 'Carregado' : 'Descarregado' }) : null,
    ];
  }


  secAgents() {
    const agentTiles = (this.integrations || []).map((a) => {
      const pathKey = AGENT_PATH[a.name];
      const hookState = h('span', { class: `pill ${a.connected ? 'ok' : ''}`, text: a.connected ? 'Hooks ativos' : 'Hooks inativos' });
      const mcpState = h('span', { class: `pill ${a.mcp_connected ? 'ok' : ''}`, text: a.mcp_connected ? 'MCP ativo' : 'MCP inativo' });
      const msg = h('p', { class: 'error', hidden: true });
      const action = (label, kind, path, body) => h('button', {
        class: `btn small ${kind}`, type: 'button', text: label,
        onClick: async (e) => {
          e.currentTarget.disabled = true;
          try {
            await post(path, body);
            this.integrations = await api('/api/integrations');
            this.renderBody();
          } catch (err) {
            msg.hidden = false;
            msg.textContent = err.message;
            e.currentTarget.disabled = false;
          }
        },
      });
      const connect = (label) => action(label, 'primary', '/api/integrations/connect', { agent: a.name, force: true });
      const buttons = [];
      if (!a.connected && !a.mcp_connected) buttons.push(connect('Conectar agente'));
      else {
        if (!a.mcp_connected) buttons.push(connect('Registrar MCP'));
        else if (!a.connected) buttons.push(connect('Ativar hooks'));
        buttons.push(action('Desconectar', 'danger', '/api/integrations/disconnect', { agent: a.name }));
      }
      return h('div', { class: 'surface cfg-agent' },
        h('div', { class: 'cfg-agent-title' }, agentBadge(a.name), h('h3', { text: a.display })),
        h('div', { class: 'pill-wrap' }, hookState, mcpState),
        h('p', { class: 'note', text: a.how }),
        h('div', { class: 'cfg-path' }, h('span', { class: 'mono', text: a.config_path })),
        h('div', { class: 'row-between note' }, h('span', { text: `${nf(a.sessions)} sessões registradas` }), h('span', { text: a.last_event_ms ? `Último: ${formatDateTime(a.last_event_ms)}` : 'Nenhum evento' })),
        pathKey ? this.field(pathKey, this.textControl(pathKey), { wide: true }) : null,
        h('div', { class: 'cfg-agent-act pill-wrap' }, ...buttons),
        msg,
      );
    });
    const types = ['user_input', 'reasoning', 'response', 'tool_call', 'tool_output', 'compaction', 'subagent_start', 'session_end'].map((t) => {
      const path = `capture.types.${t}`;
      return this.field(path, this.switchControl(path, HELP[path][0]), { label: HELP[path][0] });
    });
    return [
      this.panel('Integrações', 'Conectar ou desconectar altera na hora os hooks e o registro do servidor MCP do agente (não passa por "Salvar"). Os diretórios abaixo valem após salvar e reiniciar.',
        h('div', { class: 'tile-grid cfg-agents' }, ...agentTiles)),
      this.panel('O que capturar', 'Tipos de evento gravados nas transcrições. Desligar um tipo impede que ele chegue ao armazém e à extração.',
        h('div', { class: 'cfg-grid2 cfg-types' }, ...types)),
      this.panel('Mensagens e projetos ignorados', 'Regras que mantêm fora do armazém o que não é conhecimento do usuário.',
        this.field('capture.ignored_user_input_prefixes', this.chipsControl('capture.ignored_user_input_prefixes', { placeholder: 'Novo prefixo, ex.: [SYSTEM NOTIFICATION' }), { wide: true }),
        this.field('capture.ignored_codex_subagent_kinds', this.chipsControl('capture.ignored_codex_subagent_kinds', { placeholder: 'Ex.: guardian' }), { wide: true }),
        this.field('capture.ignore_paths', this.rowsControl('capture.ignore_paths', { add: 'Adicionar caminho ou glob', empty: 'Nenhum projeto ignorado.' }), { wide: true }),
      ),
      this.panel('Limpeza do texto capturado', 'Marcadores removidos e padrões de redação aplicados antes de gravar. Remova um marcador só se tiver certeza de que ele não causa re-ingestão.',
        this.field('capture.injection_markers', this.pairsControl('capture.injection_markers'), { wide: true }),
        this.field('capture.harness_markers', this.pairsControl('capture.harness_markers'), { wide: true }),
        this.field('capture.standalone_markers', this.chipsControl('capture.standalone_markers', { placeholder: 'Ex.: [MENVANE]' }), { wide: true }),
        this.field('capture.redact_patterns', this.rowsControl('capture.redact_patterns', { add: 'Adicionar expressão regular', empty: 'Nenhum padrão de redação (segredos não seriam mascarados).' }), { wide: true }),
      ),
      this.panel('Limites', null,
        h('div', { class: 'cfg-grid2' },
          this.field('capture.max_tool_output_chars', this.numberControl('capture.max_tool_output_chars')),
          this.field('daemon.capture_timeout_ms', this.numberControl('daemon.capture_timeout_ms')),
        )),
    ];
  }

  // ------------------------------------------------------------ Pipeline

  secPipeline() {
    const stage = (label, description) => h('div', { class: 'cfg-field' },
      h('div', { class: 'cfg-field-head' }, h('span', { class: 'cfg-label', text: label }), this.infoTip(description)));
    return [
      this.panel('Estágios', 'O pipeline processa os turnos em segundo plano, em sequência.',
        this.field('pipeline.enabled', this.switchControl('pipeline.enabled', 'Pipeline ativo')),
        this.field('extraction.enabled', this.switchControl('extraction.enabled', 'Extração ativa')),
        stage('Encadeamento', 'Roda antes da extração e segue a chave de extração.'),
        stage('Indexação', 'Roda depois da extração e segue a chave de extração.')),
      this.panel('Fila e tentativas', null,
        h('div', { class: 'cfg-grid2' },
          ...['pipeline.concurrency', 'pipeline.poll_interval_ms',
            'pipeline.live_priority', 'pipeline.import_priority', 'pipeline.max_attempts',
            'pipeline.max_infra_attempts', 'pipeline.retry_interval_ms',
            'pipeline.job_preview_events', 'pipeline.job_preview_chars', 'daemon.sqlite_busy_timeout_ms'].map((path) =>
            this.field(path, this.numberControl(path))))),
      this.panel('Turnos', null, this.field('turns.inactivity_secs', this.numberControl('turns.inactivity_secs'))),
    ];
  }

  secExtraction() {
    return [
      this.panel('Idioma', 'Língua em que os episódios são escritos.',
        this.field('extraction.language', this.selectControl('extraction.language'))),
      this.panel('Limite da extração', 'Teto de segurança do conteúdo de cada turno enviado ao modelo.',
        this.field('extraction.max_input_chars', this.numberControl('extraction.max_input_chars'))),
    ];
  }

  // ------------------------------------------------------------ Entrega

  secDelivery() {
    return [
      this.panel('Injeção por prompt', 'Episódios relacionados entregues a cada prompt, quando o objetivo ou uma seção de um episódio é muito parecido com o pedido. O índice do início da sessão não depende desta chave.',
        this.field('delivery.related_enabled', this.switchControl('delivery.related_enabled', 'Injeção por prompt ativa')),
        ...['delivery.related_threshold', 'delivery.related_limit']
          .map((path) => this.field(path, this.numberControl(path)))),
      this.panel('Índice de sessão', 'Episódios entregues na abertura de cada sessão: os do projeto ou, sem projeto, os do mesmo host e pasta.',
        ...['delivery.episode_index_limit', 'delivery.token_budget', 'delivery.token_chars']
          .map((path) => this.field(path, this.numberControl(path)))),
      this.panel('Tempo e busca', null,
        this.field('delivery.timeout_ms', this.numberControl('delivery.timeout_ms')),
        this.field('daemon.inject_timeout_ms', this.numberControl('daemon.inject_timeout_ms')),
        this.field('search.result_limit', this.numberControl('search.result_limit'))),
    ];
  }

  // ------------------------------------------------------------ Recall

  secRecall() {
    return [
      this.panel('Ordenação', 'Como os episódios são ordenados: a busca por sentido e a busca por termo exato, fundidas por posição e com reforços de projeto e de host. Vale para a injeção por prompt e para a busca.',
        ...['recall.candidates', 'recall.rrf_k', 'recall.project_boost', 'recall.host_boost']
          .map((path) => this.field(path, this.numberControl(path)))),
      this.panel('Textos', 'Quanto de cada episódio e de cada consulta entra no recall.',
        ...['recall.section_max_chars', 'recall.query_max_chars']
          .map((path) => this.field(path, this.numberControl(path)))),
    ];
  }

  // ------------------------------------------------------------ Interface

  secInterface() {
    return [this.panel('Servidor local', 'A interface escuta apenas em 127.0.0.1.',
      this.field('ui.port', this.numberControl('ui.port')))];
  }

  // ------------------------------------------------------------ Prompts

  secPrompts() {
    const list = this.prompts || [];
    if (!list.length) return [this.panel('Prompts', null, h('p', { class: 'error', text: 'Não foi possível carregar os prompts.' }))];
    const cur = list.find((p) => p.name === this.promptName) || list[0];
    this.promptName = cur.name;
    const tabs = h('div', { class: 'cfg-ptabs', role: 'tablist', 'aria-label': 'Prompts' },
      ...list.map((p) => h('button', {
        class: 'chip', type: 'button', role: 'tab', 'aria-selected': p.name === cur.name ? 'true' : 'false', 'aria-pressed': p.name === cur.name ? 'true' : 'false',
        onClick: () => { this.promptName = p.name; this.renderBody(); },
      }, p.label, this.promptDraft[p.name] !== p.content ? h('span', { class: 'cfg-dot inline', title: 'Alterações não salvas' }) : null, p.customized ? h('span', { class: 'cfg-modified', text: 'modificado' }) : null)));
    const area = h('textarea', {
      class: 'field cfg-prompt mono', rows: 22, spellcheck: 'false', 'aria-label': `Prompt de ${cur.label}`, value: this.promptDraft[cur.name] ?? cur.content,
      onInput: (e) => { this.promptDraft[cur.name] = e.target.value; this.refreshAll(); this.refreshNav(); },
    });
    const info = h('p', { class: 'cfg-live' });
    const err = h('p', { class: 'cfg-error' });
    const save = h('button', { class: 'btn primary', type: 'button', text: 'Salvar prompt', onClick: () => this.savePrompt() });
    const discard = h('button', { class: 'btn', type: 'button', text: 'Descartar alterações', onClick: () => { this.promptDraft[cur.name] = cur.content; this.renderBody(); } });
    const restore = h('button', { class: 'btn', type: 'button', text: 'Restaurar padrão', disabled: !cur.customized, onClick: () => this.resetPrompt() });
    this.refreshers.push(() => {
      const text = this.promptDraft[cur.name] ?? '';
      const dirty = text !== cur.content;
      const problem = this.promptProblem(cur, text);
      info.textContent = `${nf(text.length)} caracteres · ${nf(text.split('\n').length)} linhas${dirty ? ' · alterações não salvas' : ''}`;
      err.textContent = problem || '';
      save.disabled = !dirty || !!problem || this.promptBusy;
      discard.disabled = !dirty;
    });
    const state = cur.customized ? h('span', { class: 'pill warm', text: 'Modificado' }) : h('span', { class: 'pill', text: 'Padrão do Menvane' });
    return [this.panel('Prompts', 'Instruções enviadas aos modelos. Ficam no banco de dados e a próxima execução já usa o texto salvo.',
      tabs,
      h('div', { class: 'cfg-prompt-meta' }, state),
      cur.requires.length ? this.callout('info', `Este template precisa conter: ${cur.requires.join(', ')}.`) : null,
      area, info, err,
      h('div', { class: 'cfg-foot-actions left' }, save, discard, restore),
    )];
  }

  promptProblem(p, text) {
    if (!text.trim()) return 'O prompt não pode ficar vazio.';
    for (const marker of p.requires || []) if (!text.includes(marker)) return `Falta ${marker}.`;
    return null;
  }

  async savePrompt() {
    const cur = (this.prompts || []).find((p) => p.name === this.promptName);
    if (!cur) return;
    const text = this.promptDraft[cur.name];
    if (text === cur.content || this.promptProblem(cur, text)) return;
    this.promptBusy = true;
    try {
      const view = await api(`/api/prompts/${cur.name}`, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ content: text }) });
      this.replacePrompt(view);
      this.toast('Prompt salvo. Já vale na próxima execução.');
    } catch (e) {
      this.toast(`Erro ao salvar o prompt: ${e.message}`);
    }
    this.promptBusy = false;
    this.renderBody();
  }

  async resetPrompt() {
    const cur = (this.prompts || []).find((p) => p.name === this.promptName);
    if (!cur || !cur.customized) return;
    this.promptBusy = true;
    try {
      this.replacePrompt(await api(`/api/prompts/${cur.name}`, { method: 'DELETE' }));
      this.toast('Prompt restaurado ao padrão.');
    } catch (e) {
      this.toast(`Erro ao restaurar o prompt: ${e.message}`);
    }
    this.promptBusy = false;
    this.renderBody();
  }

  replacePrompt(view) {
    this.prompts = this.prompts.map((p) => (p.name === view.name ? view : p));
    this.promptDraft[view.name] = view.content;
  }

  secImport() {
    if (!this.importPanel) {
      this.importPanel = new ImportPanel(() => {
        if (this.section === 'import') this.renderBody();
      });
    }
    this.importPanel.mount();
    return [this.importPanel.render()];
  }
}

async function copyText(text, btn) {
  try {
    await navigator.clipboard.writeText(text);
  } catch (_) {
    const ta = h('textarea', { value: text, style: { position: 'fixed', opacity: '0' } });
    document.body.append(ta);
    ta.select();
    try { document.execCommand('copy'); } catch (__) { /* sem área de transferência */ }
    ta.remove();
  }
  if (btn) {
    btn.textContent = 'Copiado';
    setTimeout(() => { btn.textContent = 'Copiar'; }, 1800);
  }
}

// ============================================================================ Roteamento

const PAGES = {
  dashboard: [DashboardPage, 'Painel'],
  episodes: [EpisodesPage, 'Episódios'],
  sessions: [SessionsPage, 'Sessões'],
  activity: [ActivityPage, 'Atividade'],
  review: [ReviewPage, 'Revisão'],
  settings: [SettingsPage, 'Configurações'],
};

let current = null;

let lastHash = location.hash;
let suppressHash = false;

function legacyRoute(hash) {
  const [routePart, query = ''] = hash.split('?');
  const parts = routePart.split('/');
  const q = query ? `?${query}` : '';
  if (parts[0] === 'pipeline') return `dashboard${q}`;
  if (parts[0] === 'turns' && !parts[1]) return `sessions${q}`;
  return null;
}

function route() {
  if (suppressHash) {
    suppressHash = false;
    return;
  }
  let hash = location.hash.replace(/^#\/?/, '') || 'episodes';
  // Legacy routes for turn links.
  const legacy = legacyRoute(hash);
  if (legacy) {
    hash = legacy;
    try { history.replaceState(null, '', `#/${legacy}`); } catch (_) { /* sem history */ }
  }
  const [routePart, queryPart = ''] = hash.split('?');
  const parts = routePart.split('/');
  const section = parts[0] || 'episodes';
  const param = parts[1] || null;

  // Preserve in-progress settings drafts while navigating between sections.
  if (section === 'settings' && current instanceof SettingsPage) {
    current.go(param);
    lastHash = location.hash;
    return;
  }
  if (current && current.canLeave && !current.canLeave()) {
    suppressHash = true;
    location.hash = lastHash;
    return;
  }

  let PageClass;
  let title;
  let turnParam = null;

  if (section === 'episodes' && param) {
    PageClass = EpisodeDetailPage;
    title = 'Episódio';
  } else if (section === 'turns' && param) {
    PageClass = SessionDetailPage;
    title = 'Sessão';
    turnParam = decodeURIComponent(param);
  } else if (section === 'sessions' && parts[2] === 'turns' && parts[3]) {
    PageClass = SessionDetailPage;
    title = 'Sessão';
    turnParam = decodeURIComponent(parts[3]);
  } else if (section === 'sessions' && param) {
    PageClass = SessionDetailPage;
    title = 'Sessão';
  } else {
    const entry = PAGES[section] || PAGES.episodes;
    PageClass = entry[0];
    title = entry[1];
  }

  const view = document.getElementById('view');
  if (current && current.unmount) current.unmount();
  current = PageClass === SessionDetailPage
    ? new SessionDetailPage(section === 'turns' ? null : param, turnParam)
    : new PageClass(param);
  view.replaceChildren(current.el);
  view.scrollTop = 0;
  if (current.mount) current.mount();
  document.title = `${title} · Menvane`;
  lastHash = location.hash;

  document.querySelectorAll('.nav a').forEach((a) => {
    if (a.dataset.route === (section === 'turns' ? 'sessions' : section)) a.setAttribute('aria-current', 'page');
    else a.removeAttribute('aria-current');
  });
}

window.addEventListener('hashchange', route);
window.addEventListener('DOMContentLoaded', () => {
  initTheme();
  route();
  refreshStatus();
  setInterval(refreshStatus, 8000);
});
