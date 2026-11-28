'use strict';

// Search-as-you-type UI. Every suggestion, product and price comes from the
// same-origin API; this file contains no catalogue data of its own.

const DEBOUNCE_MS = 120;
const MIN_QUERY = 2;
const MAX_SUGGESTIONS = 5;

const EMPTY_TEXT = 'Ничего не найдено. Попробуйте изменить запрос.';
const EMPTY_AGENT_ALTERNATIVES = 'Точных совпадений нет — проверьте обоснованные альтернативы ниже.';

const ui = {
  shell: document.getElementById('shell'),
  brandLabel: document.getElementById('brand-label'),
  quickQueries: document.getElementById('quick-queries'),
  form: document.getElementById('search-form'),
  input: document.getElementById('q'),
  clear: document.getElementById('clear-q'),
  suggestions: document.getElementById('suggestions'),
  results: document.getElementById('results'),
  meta: document.getElementById('meta'),
  explanation: document.getElementById('explanation'),
  error: document.getElementById('error'),
  errorText: document.getElementById('error-text'),
  retry: document.getElementById('retry'),
  loading: document.getElementById('loading'),
  empty: document.getElementById('empty'),
  emptyText: document.getElementById('empty-text'),
  emptyHint: document.getElementById('empty-hint'),
  filters: document.getElementById('filters'),
  filtersToggle: document.getElementById('filters-toggle'),
  resetFilters: document.getElementById('reset-filters'),
  brand: document.getElementById('brand'),
  type: document.getElementById('type'),
  min: document.getElementById('min-price'),
  max: document.getElementById('max-price'),
  available: document.getElementById('available'),
  sort: document.getElementById('sort'),
  modal: document.getElementById('product-modal'),
  modalBody: document.getElementById('modal-body'),
  closeModal: document.getElementById('close-modal'),
  modeSearch: document.getElementById('mode-search'),
  modeAgent: document.getElementById('mode-agent'),
  agentPanel: document.getElementById('agent-panel'),
};

const state = {
  generation: 0,
  controller: null,
  suggestionGeneration: 0,
  suggestionController: null,
  searchTimer: null,
  filterTimer: null,
  suggestTimer: null,
  suggestions: [],
  active: -1,
  composing: false,
  hasResults: false,
  sessionId: sessionId(),
  mode: 'search',
  agentModel: '',
};

// ---------------------------------------------------------------- utility

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = String(text);
  return node;
}

// Defensive text hygiene for the agent path: a backend update must never be
// able to put a serialized payload on screen, even inside a prose sentence.
function matchingBracket(text, start) {
  const open = text[start];
  const close = open === '{' ? '}' : ']';
  let depth = 0;
  let quoted = false;
  let escaped = false;
  for (let i = start; i < text.length; i += 1) {
    const ch = text[i];
    if (quoted) {
      if (escaped) { escaped = false; continue; }
      if (ch === '\\') { escaped = true; continue; }
      if (ch === '"') quoted = false;
      continue;
    }
    if (ch === '"') { quoted = true; continue; }
    if (ch === open) depth += 1;
    else if (ch === close) {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function stripJsonBlocks(text) {
  let out = '';
  for (let i = 0; i < text.length;) {
    const ch = text[i];
    if (ch === '{' || ch === '[') {
      const end = matchingBracket(text, i);
      if (end > i) { i = end + 1; continue; }
    }
    out += ch;
    i += 1;
  }
  return out;
}

const JSON_KEYS = 'tool|doc_id|items|title|detail|query|arguments|reasons|card|answer|violation|'
  + 'satisfies|total|priced|requested|quantity|key|value|price|vendor|sku|availability|error|'
  + 'steps|products|alternatives|clarification|usage|model|exact|diff|kind|reason|'
  + 'prompt_tokens|completion_tokens|cost_usd|calls';

function cleanText(value, max) {
  let text = stripJsonBlocks(String(value == null ? '' : value));
  text = text.replace(/"[A-Za-z_][\w-]*"\s*:\s*("[^"]*"|-?[\d.eE]+|true|false|null)/gi, ' ');
  text = text.replace(new RegExp('["\']?(' + JSON_KEYS + ')["\']?\\s*[:,]\\s*', 'gi'), ' ');
  text = text.replace(/\s+([,.;:])\s*/g, '$1 ').replace(/\s{2,}/g, ' ').trim();
  // A serialized fragment that survived the passes is dropped, not displayed.
  if (/\{\s*"|"\s*:\s*"/.test(text)) text = '';
  return max && text.length > max ? text.slice(0, max - 1) + '…' : text;
}

function svgIcon(kind, className) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  if (className) svg.setAttribute('class', className);
  const path = (d) => {
    const node = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    node.setAttribute('d', d);
    svg.appendChild(node);
  };
  if (kind === 'search') {
    const circle = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
    circle.setAttribute('cx', '10.8');
    circle.setAttribute('cy', '10.8');
    circle.setAttribute('r', '6.4');
    svg.appendChild(circle);
    path('M15.7 15.7 21 21');
  } else if (kind === 'insert') {
    path('M9 14 4 9l5-5');
    path('M4 9h10a6 6 0 0 1 0 12H9');
  } else if (kind === 'close') {
    path('M6 6 18 18M18 6 6 18');
  }
  return svg;
}

function readCookie(name) {
  const prefix = name + '=';
  for (const part of document.cookie.split(';')) {
    const cookie = part.trim();
    if (cookie.startsWith(prefix)) return decodeURIComponent(cookie.slice(prefix.length));
  }
  return '';
}

function sessionId() {
  let id = readCookie('ear_sid');
  if (!id) {
    const random = globalThis.crypto && crypto.randomUUID
      ? crypto.randomUUID()
      : `s-${Date.now()}-${Math.random().toString(36).slice(2)}`;
    id = random.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 64) || 'session';
    document.cookie = `ear_sid=${id}; path=/; max-age=86400; SameSite=Lax`;
  }
  return id;
}

function safeHttpUrl(value) {
  if (!value) return '';
  try {
    const url = new URL(value, location.href);
    return url.protocol === 'http:' || url.protocol === 'https:' ? url.href : '';
  } catch (_) {
    return '';
  }
}

function queryValue() {
  return ui.input.value.trim();
}

function setMeta(text) {
  ui.meta.replaceChildren(document.createTextNode(text));
}

function showError(message) {
  ui.errorText.textContent = 'Не удалось выполнить запрос: ' + cleanText(message, 160);
  ui.error.hidden = false;
  ui.loading.hidden = true;
}

function appendHighlighted(parent, text, query) {
  const value = text == null ? '' : String(text);
  const tokens = [...new Set(
    (query || '').toLowerCase().split(/[^\p{L}\p{N}]+/u).filter((token) => token.length >= MIN_QUERY)
  )];
  if (!tokens.length) {
    parent.textContent = value;
    return;
  }
  const lower = value.toLowerCase();
  const ranges = [];
  for (const token of tokens) {
    let from = 0;
    while (from < lower.length) {
      const found = lower.indexOf(token, from);
      if (found < 0) break;
      ranges.push([found, found + token.length]);
      from = found + token.length;
    }
  }
  ranges.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  let cursor = 0;
  for (const [start, end] of ranges) {
    if (start < cursor) continue;
    if (start > cursor) parent.appendChild(document.createTextNode(value.slice(cursor, start)));
    parent.appendChild(el('mark', '', value.slice(start, end)));
    cursor = end;
  }
  if (cursor < value.length) parent.appendChild(document.createTextNode(value.slice(cursor)));
}

// ---------------------------------------------------------------- products

function fillImage(box, imageUrl, title) {
  const url = safeHttpUrl(imageUrl);
  if (!url) {
    box.appendChild(el('div', 'media-placeholder'));
    box.firstChild.setAttribute('aria-hidden', 'true');
    return;
  }
  const img = el('img');
  img.alt = title || '';
  img.loading = 'lazy';
  img.decoding = 'async';
  img.src = url;
  img.onerror = () => {
    img.remove();
    const placeholder = el('div', 'media-placeholder');
    placeholder.setAttribute('aria-hidden', 'true');
    box.appendChild(placeholder);
  };
  box.appendChild(img);
}

function card(hit, query, index = 0) {
  const article = el('article', 'product-item');
  article.dataset.docId = hit.doc_id;
  // CSS-only stagger: the render stays atomic and no timer can outlive it.
  article.style.animationDelay = (Math.min(index, 7) * 16) + 'ms';

  const picture = el('button', 'product-image');
  picture.type = 'button';
  picture.setAttribute('aria-label', 'Подробнее о товаре: ' + (hit.title || hit.doc_id));
  fillImage(picture, hit.picture, hit.title);
  article.appendChild(picture);

  const info = el('div', 'product-info');
  const title = el('button', 'product-title');
  title.type = 'button';
  appendHighlighted(title, hit.title || `Товар ${hit.doc_id}`, query);
  info.appendChild(title);

  const priceText = humanizePrice(hit.price);
  info.appendChild(el('div', 'product-price' + (hit.price ? '' : ' muted'), priceText));
  if (hit.availability && hit.availability !== 'false') {
    const available = hit.availability === true || hit.availability === 'true';
    info.appendChild(
      el('div', 'product-availability', available ? 'В наличии' : String(hit.availability))
    );
  }
  article.appendChild(info);

  const open = () => openProduct(hit.doc_id);
  picture.addEventListener('click', open);
  title.addEventListener('click', open);
  return article;
}

// --------------------------------------------------------------- searching

function searchParams(partial, query) {
  const params = new URLSearchParams();
  params.set('q', query);
  params.set('partial', partial ? '1' : '0');
  params.set('session_id', state.sessionId);
  if (ui.brand.value) params.set('brand', ui.brand.value);
  if (ui.type.value) params.set('type', ui.type.value);
  if (ui.available.checked) params.set('available', '1');
  if (ui.min.value) params.set('min', ui.min.value);
  if (ui.max.value) params.set('max', ui.max.value);
  if (ui.sort.value && ui.sort.value !== 'relevance') params.set('sort', ui.sort.value);
  return params;
}

function syncUrl(query) {
  const params = searchParams(false, query);
  params.delete('q');
  params.delete('session_id');
  params.delete('partial');
  const suffix = params.toString();
  const url = query ? `?q=${encodeURIComponent(query)}${suffix ? '&' + suffix : ''}` : (suffix ? `?${suffix}` : location.pathname);
  history.replaceState(null, '', url);
}

function populateFacets(facets) {
  const fill = (select, values, label) => {
    if (!select || !Array.isArray(values)) return;
    const current = select.value;
    const fragment = document.createDocumentFragment();
    fragment.appendChild(el('option', '', label)).value = '';
    for (const value of values) {
      const option = el('option', '', value);
      option.value = value;
      fragment.appendChild(option);
    }
    select.replaceChildren(fragment);
    select.value = values.includes(current) ? current : '';
  };
  fill(ui.brand, facets && facets.brands, 'Все производители');
  fill(ui.type, facets && facets.types, 'Все типы');
}

// Chips are made only from facet values the API actually returned. No query
// example, product name or price is stored in this file.
function renderQuickQueries(facets) {
  if (!facets) return;
  const values = [];
  const add = (value) => {
    const text = typeof value === 'string' ? value.trim() : '';
    if (!text || values.length >= 6) return;
    if (values.some((v) => v.toLowerCase() === text.toLowerCase())) return;
    values.push(text);
  };
  const types = Array.isArray(facets.types) ? facets.types : [];
  const brands = Array.isArray(facets.brands) ? facets.brands : [];
  for (const value of types.slice(0, 3)) add(value);
  for (const value of brands.slice(0, 3)) add(value);
  if (!values.length) {
    ui.quickQueries.hidden = true;
    ui.quickQueries.replaceChildren();
    return;
  }
  const fragment = document.createDocumentFragment();
  for (const value of values) {
    const chip = el('button', 'quick-chip', value);
    chip.type = 'button';
    chip.addEventListener('click', () => applyQuickQuery(value));
    fragment.appendChild(chip);
  }
  ui.quickQueries.replaceChildren(fragment);
  ui.quickQueries.hidden = false;
}

function applyQuickQuery(value) {
  ui.input.value = value;
  ui.clear.hidden = false;
  hideSuggestions();
  clearTimeout(state.searchTimer);
  clearTimeout(state.suggestTimer);
  clearTimeout(state.filterTimer);
  performSearch(false);
  ui.input.focus();
}

function renderExplanation(explanation) {
  const items = explanation && Array.isArray(explanation.items) ? explanation.items : [];
  if (!items.length) {
    ui.explanation.hidden = true;
    ui.explanation.replaceChildren();
    return;
  }
  const fragment = document.createDocumentFragment();
  for (const item of items) {
    const chip = el('span', 'alternative');
    chip.appendChild(el('b', '', (item.title || 'Запрос') + ': '));
    chip.appendChild(document.createTextNode(item.detail || ''));
    fragment.appendChild(chip);
  }
  ui.explanation.replaceChildren(fragment);
  ui.explanation.hidden = false;
}

function plural(count, one, few, many) {
  const mod100 = count % 100;
  const mod10 = count % 10;
  if (mod100 >= 11 && mod100 <= 14) return many;
  if (mod10 === 1) return one;
  if (mod10 >= 2 && mod10 <= 4) return few;
  return many;
}

function render(data, query, partial) {
  // A response for an older query must never be presented as current.
  if (queryValue() !== query) return;

  const hits = Array.isArray(data.hits) ? data.hits : [];
  const fragment = document.createDocumentFragment();
  for (let i = 0; i < hits.length; i += 1) fragment.appendChild(card(hits[i], query, i));
  // One atomic swap: the grid is never emptied while a newer request runs.
  ui.results.replaceChildren(fragment);
  state.hasResults = hits.length > 0;
  ui.empty.hidden = !query || hits.length > 0;
  ui.emptyText.textContent = EMPTY_TEXT;
  ui.emptyHint.hidden = false;
  ui.error.hidden = true;

  if (query && hits.length) {
    setMeta(`Найдено ${hits.length} ${plural(hits.length, 'товар', 'товара', 'товаров')} по запросу «${query}»`);
  } else if (query) {
    setMeta(`По запросу «${query}» ничего не найдено`);
  } else {
    setMeta('Введите запрос, чтобы увидеть товары из каталога.');
  }
  renderExplanation(data.explanation);
  populateFacets(data.facets);
  renderQuickQueries(data.facets);
  if (!partial) syncUrl(query);
}

async function fetchJson(url, signal) {
  const response = await fetch(url, { signal, headers: { Accept: 'application/json' } });
  if (!response.ok) throw new Error('HTTP ' + response.status);
  return response.json();
}

async function postJson(url, body, signal) {
  const response = await fetch(url, {
    method: 'POST',
    signal,
    headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!response.ok) throw new Error('HTTP ' + response.status);
  return response.json();
}

async function performSearch(partial) {
  const query = queryValue();
  const mode = state.mode;
  const generation = ++state.generation;
  if (state.controller) state.controller.abort();
  const controller = new AbortController();
  state.controller = controller;

  ui.loading.hidden = !query;
  if (query) setMeta(mode === 'agent' ? 'Агент ищет…' : 'Ищем…');

  try {
    let data;
    if (mode === 'agent') {
      data = await postJson('/agent', { query, session_id: state.sessionId }, controller.signal);
    } else {
      const params = searchParams(partial, query);
      data = await fetchJson('/search?' + params.toString(), controller.signal);
    }
    // A response is current only if neither the query, the mode nor a newer
    // request has superseded the one that produced it.
    if (generation !== state.generation || queryValue() !== query || state.mode !== mode) return;
    if (mode === 'agent') renderAgent(data, query, partial);
    else render(data, query, partial);
  } catch (error) {
    // Aborted requests are a normal consequence of typing, not an error.
    if (error && error.name === 'AbortError') return;
    if (generation !== state.generation || state.mode !== mode) return;
    // Never leave an older answer on screen under the failed query.
    ui.results.replaceChildren();
    state.hasResults = false;
    ui.empty.hidden = true;
    renderExplanation(null);
    clearAgentUI();
    setMeta('Результаты не загружены.');
    showError(error && error.message ? error.message : String(error));
  } finally {
    if (generation === state.generation) {
      ui.loading.hidden = true;
      state.controller = null;
    }
  }
}

function scheduleSearch(partial) {
  clearTimeout(state.searchTimer);
  state.searchTimer = setTimeout(() => performSearch(partial), DEBOUNCE_MS);
}

// ---------------------------------------------------------------- EAR Agent

function clearAgentUI() {
  ui.agentPanel.replaceChildren();
  ui.agentPanel.hidden = true;
}

const STEP_TOOL_LABELS = {
  search_products: 'Поиск товаров',
  get_product: 'Карточка товара',
  validate_constraints: 'Проверка ограничений',
  find_alternatives: 'Альтернативы',
  compare_products: 'Сравнение',
  calculate_total: 'Итого',
  get_recommendations: 'Рекомендации',
};

function shortenStepText(value, max) {
  return cleanText(value, max);
}

function parseStepDetail(detail) {
  if (detail && typeof detail === 'object') return detail;
  const text = detail == null ? '' : String(detail);
  try {
    const parsed = JSON.parse(text);
    return parsed && typeof parsed === 'object' ? parsed : null;
  } catch (_) {
    return null;
  }
}

function stepLabel(info, title) {
  const tool = info && typeof info.tool === 'string' ? info.tool : '';
  if (STEP_TOOL_LABELS[tool]) return STEP_TOOL_LABELS[tool];
  const name = String(title || '').trim();
  for (const label of Object.values(STEP_TOOL_LABELS)) {
    if (name === label) return label;
  }
  return '';
}

function stepPrefix(label, title, body) {
  if (!body) return '';
  // The backend already puts the label in step.title; do not print it twice.
  if (label && String(title || '').trim() !== label) return label + ' — ' + body;
  return body;
}

function stepAttribute(attributes, pattern) {
  if (!Array.isArray(attributes)) return '';
  for (const attribute of attributes) {
    if (attribute && typeof attribute.key === 'string' && pattern.test(attribute.key) && attribute.value) {
      return shortenStepText(attribute.value, 24);
    }
  }
  return '';
}

function stepSummary(step) {
  const detail = step && step.detail != null ? step.detail : '';
  const raw = typeof detail === 'string' ? detail : '';
  const title = cleanText(step && step.title ? step.title : '', 60);
  const info = parseStepDetail(detail);
  const label = stepLabel(info, title);
  const fallback = (label || 'Инструмент') + ' — JSON stdout omitted';
  if (!info) {
    if (!raw && !detail) return '';
    if (typeof detail === 'object' || raw.trim().startsWith('{') || raw.includes('"tool"')) return fallback;
    return shortenStepText(raw, 90);
  }

  const tool = typeof info.tool === 'string' ? info.tool : '';
  let body = '';
  if (tool === 'search_products') {
    const items = Array.isArray(info.items) ? info.items : [];
    body = `Найдено ${items.length} ${plural(items.length, 'товар', 'товара', 'товаров')}`;
    const names = items.slice(0, 2)
      .map((item) => item && item.title ? shortenStepText(item.title, 50) : '')
      .filter(Boolean);
    if (names.length) body += ': ' + names.join(', ');
  } else if (tool === 'get_product') {
    const name = info.title ? shortenStepText(info.title, 52) : '';
    const price = stepAttribute(info.attributes, /цен|price/i);
    const memory = stepAttribute(info.attributes, /памят|memor|ddr/i);
    body = [name, price, memory].filter(Boolean).join(' · ');
  } else if (tool === 'validate_constraints') {
    if (info.satisfies === true || info.satisfies === 'true') {
      body = 'Цена/характеристики: выполнено';
    } else if (info.violation && info.violation !== 'none') {
      body = 'нарушение: ' + shortenStepText(info.violation, 48);
    }
  } else if (tool === 'find_alternatives') {
    const alternatives = Array.isArray(info.alternatives) ? info.alternatives : [];
    body = `${alternatives.length} ${plural(alternatives.length, 'альтернатива', 'альтернативы', 'альтернатив')}`;
    const reasons = [];
    for (const item of alternatives) {
      if (!item || !Array.isArray(item.reasons)) continue;
      for (const reason of item.reasons) {
        const caption = humanizeReason(reason);
        if (caption) reasons.push(caption);
      }
    }
    const unique = [...new Set(reasons)].slice(0, 3);
    if (unique.length) body += ': ' + unique.join(', ');
  } else if (tool === 'compare_products') {
    const items = Array.isArray(info.items) ? info.items : [];
    const diff = Array.isArray(info.diff) ? info.diff : [];
    body = `${items.length} ${plural(items.length, 'товар', 'товара', 'товаров')} · отличий: ${diff.length}`;
  } else if (tool === 'calculate_total') {
    if (info.total !== undefined && info.total !== null && info.total !== '') {
      body = String(info.total);
      if (info.priced !== undefined && info.requested !== undefined) {
        body += ` (${info.priced}/${info.requested} с ценой)`;
      }
      if (info.quantity !== undefined && info.quantity !== 1) body += ` ×${info.quantity}`;
    }
  } else if (tool === 'get_recommendations') {
    const items = Array.isArray(info.items) ? info.items : [];
    body = `${items.length} ${plural(items.length, 'рекомендация', 'рекомендации', 'рекомендаций')}`;
    const kinds = [];
    for (const item of items) {
      if (item && item.kind) kinds.push(shortenStepText(item.kind, 20));
    }
    const unique = [...new Set(kinds)].slice(0, 3);
    if (unique.length) body += ': ' + unique.join(', ');
  }

  if (!body) return fallback;
  return shortenStepText(stepPrefix(label, title, body), 130);
}

// Human formatting for agent data: no backend keys, currency codes or raw
// unseparated numbers ever reach the screen.
function formatAmount(value) {
  const raw = String(value == null ? '' : value).trim().replace(/[\s\u00a0\u202f]/g, '');
  const match = /^(\d+)(?:[.,](\d+))?$/.exec(raw);
  if (!match) return '';
  const whole = match[1].replace(/^0+(?=\d)/, '');
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ' ');
  return match[2] ? grouped + ',' + match[2] : grouped;
}

// Catalogue prices arrive as e.g. "1143183 RUR"; keep descriptive prices
// ("Цена уточняется") untouched and format numeric amounts the same way.
function humanizePrice(value) {
  const text = String(value == null ? '' : value).trim();
  if (!text) return 'Цена уточняется';
  const match = text.match(/^([\d\s.,\u00a0\u202f]+)\s*(?:RUR|руб\.?|₽)?\s*[.!]?$/i);
  if (!match) return text;
  const amount = formatAmount(match[1]);
  return amount ? amount + ' ₽' : text.replace(/\bRUR\b/gi, '').trim();
}

function humanizeReason(value) {
  const text = cleanText(value, 120);
  if (!text) return '';
  const priced = text.match(/цена\s+([\d\s.,\u00a0\u202f]+)/i)
    || text.match(/\bactual\s*=\s*([\d\s.,\u00a0\u202f]+)/i);
  const amount = priced ? formatAmount(priced[1]) : '';

  if (/price_exceeded|over[\s_-]?budget/i.test(text)) {
    return amount ? `Цена ${amount} ₽ выше бюджета` : 'Цена выше бюджета';
  }
  if (/price_below_min|below[\s_-]?min/i.test(text)) {
    return amount ? `Цена ${amount} ₽ ниже заданного минимума` : 'Цена ниже заданного минимума';
  }
  if (/manufacturer|vendor|бренд|производител/i.test(text)) return 'Другой производитель';
  if (/configur|конфигурац/i.test(text)) return 'Другая конфигурация';
  if (/memory[\s_-]?type|ddr\d/i.test(text)) return 'Другой тип памяти';
  if (/memory[\s_-]?gb|объём памят|объем памят/i.test(text)) return 'Другой объём памяти';
  if (/price_missing|цена.*(не указан|отсутств)/i.test(text)) return 'Цена не указана';
  if (/exclusion|excluded|исключ/i.test(text)) return 'Не подходит по условиям запроса';
  return 'Не подошло по условиям запроса';
}

function stepFoundCount(step) {
  const info = parseStepDetail(step && step.detail);
  if (info && Array.isArray(info.items)) return info.items.length;
  const raw = typeof (step && step.detail) === 'string' ? step.detail : '';
  const match = raw.match(/Найдено\s+(\d+)/i);
  return match ? Number(match[1]) : -1;
}

// Only consecutive steps with the same title are merged; the best detail is
// the one that actually found most items, never a synthesized summary.
function groupSteps(steps) {
  const groups = [];
  for (const step of steps) {
    const title = cleanText(step && step.title ? step.title : '', 60) || 'Этап';
    const found = stepFoundCount(step);
    const last = groups[groups.length - 1];
    if (last && last.title === title) {
      last.count += 1;
      if (found > last.bestFound) {
        last.best = step;
        last.bestFound = found;
      }
    } else {
      groups.push({ title, count: 1, best: step, bestFound: found });
    }
  }
  return groups;
}

// Boilerplate that only restates the alternatives is reduced to one line;
// a real model question (interrogative or with “?”) is kept verbatim.
function clarificationText(value) {
  const text = cleanText(value, 240);
  if (!text) return '';
  const genuineQuestion = /[?？]/.test(text)
    || /\b(какой|какая|какие|какое|сколько|хотите|желаете|подскажите|подходит ли)\b/i.test(text);
  if (genuineQuestion || !/альтернатив|alternativ/i.test(text)) return text;
  const repeatsReason = /не удовлетворяют|не удовлетворяет|цена выше|превыш|ограничен|найденные товары|найденных товаров/i.test(text)
    || /уточните бюджет|выберите альтернатив/i.test(text);
  return repeatsReason ? 'Уточните бюджет или выберите альтернативу.' : text;
}

function renderAgent(data, query, partial) {
  // A response for an older query must never be presented as current.
  if (queryValue() !== query) return;
  const unavailable = !!(data && data.error === 'agent_unavailable');
  const products = data && Array.isArray(data.products) ? data.products : [];
  const alternatives = data && Array.isArray(data.alternatives) ? data.alternatives : [];
  let shownAlternatives = 0;

  // Products always use the same renderer and the same grid as /search.
  const grid = document.createDocumentFragment();
  for (let i = 0; i < products.length; i += 1) grid.appendChild(card(products[i], query, i));
  ui.results.replaceChildren(grid);
  state.hasResults = products.length > 0;
  ui.empty.hidden = !query || products.length > 0;
  ui.emptyHint.hidden = true;
  ui.error.hidden = true;
  renderExplanation(null);

  const panel = document.createDocumentFragment();
  if (unavailable) {
    // Fallback products come from the API: behave like normal search.
    panel.appendChild(el('div', 'agent-notice', 'Агент недоступен — показаны результаты обычного поиска.'));
  } else {
    const answer = cleanText(data && typeof data.answer === 'string' ? data.answer : '', 500);
    if (answer) panel.appendChild(el('p', 'agent-answer', answer));

    const steps = data && Array.isArray(data.steps) ? data.steps : [];
    if (steps.length) {
      const list = el('ol', 'agent-plan');
      for (const group of groupSteps(steps)) {
        const item = el('li', 'agent-step');
        const suffix = group.count > 1
          ? ` · ${group.count} ${plural(group.count, 'попытка', 'попытки', 'попыток')}`
          : '';
        const body = el('div', 'agent-step-body');
        body.appendChild(el('span', 'agent-step-title', group.title + suffix));
        const detail = stepSummary(group.best);
        if (detail) body.appendChild(el('span', 'agent-step-detail', detail));
        item.appendChild(body);
        list.appendChild(item);
      }
      panel.appendChild(list);
    }

    const clarification = clarificationText(data && typeof data.clarification === 'string' ? data.clarification : '');
    if (clarification) {
      const box = el('div', 'agent-clarification');
      box.appendChild(el('span', 'agent-block-label', 'Уточнение'));
      box.appendChild(el('div', 'agent-clarification-text', clarification));
      panel.appendChild(box);
    }

    // Alternatives are real catalogue cards, but never part of #results:
    // exact-match counts and state.hasResults only ever use `products`.
    const alternativeCards = [];
    for (const item of alternatives) {
      const hit = item && item.card && typeof item.card === 'object' ? item.card : item;
      if (!hit || typeof hit !== 'object' || (!hit.doc_id && !hit.title)) continue;
      const wrapper = el('div', 'agent-alternative');
      wrapper.appendChild(card(hit, query));
      const reasons = item && Array.isArray(item.reasons) ? item.reasons : [];
      const captions = [...new Set(reasons.map(humanizeReason).filter(Boolean))].slice(0, 2);
      if (captions.length) wrapper.appendChild(el('div', 'agent-alternative-reason', captions.join(' · ')));
      alternativeCards.push(wrapper);
      shownAlternatives += 1;
    }
    if (alternativeCards.length) {
      const box = el('div', 'agent-alternatives');
      box.appendChild(el('div', 'agent-block-label', 'Альтернативы'));
      const grid = el('div', 'grid agent-alternatives-grid');
      for (const wrapper of alternativeCards) grid.appendChild(wrapper);
      box.appendChild(grid);
      panel.appendChild(box);
    }

    const usage = data && data.usage && typeof data.usage === 'object' ? data.usage : null;
    if (usage) {
      const parts = [];
      if (usage.calls !== undefined) parts.push('Вызовов: ' + usage.calls);
      if (usage.prompt_tokens !== undefined || usage.completion_tokens !== undefined) {
        parts.push('Токены: ' + (usage.prompt_tokens === undefined ? '—' : usage.prompt_tokens)
          + '/' + (usage.completion_tokens === undefined ? '—' : usage.completion_tokens));
      }
      if (usage.cost_usd !== undefined) parts.push('$' + usage.cost_usd);
      const line = el('div', 'agent-usage');
      if (parts.length) line.appendChild(document.createTextNode(cleanText(parts.join(' · '), 160) + ' · '));
      line.appendChild(el('span', 'agent-model', cleanText(usage.model || state.agentModel || '—', 60)));
      panel.appendChild(line);
    }
  }

  ui.emptyText.textContent = !unavailable && products.length === 0 && shownAlternatives > 0
    ? EMPTY_AGENT_ALTERNATIVES
    : EMPTY_TEXT;

  // One atomic swap: no half-rendered agent panel is ever visible.
  if (panel.childNodes.length) {
    ui.agentPanel.replaceChildren(panel);
    ui.agentPanel.hidden = false;
  } else {
    clearAgentUI();
  }

  const noun = plural(products.length, 'товар', 'товара', 'товаров');
  if (unavailable && query) {
    setMeta(products.length
      ? `Найдено ${products.length} ${noun} по запросу «${query}»`
      : `По запросу «${query}» ничего не найдено`);
  } else if (query) {
    setMeta(`Агент · точных совпадений: ${products.length} · альтернатив: ${alternatives.length}`);
  } else {
    setMeta(unavailable ? 'Результаты не загружены.' : 'Введите запрос для EAR Agent.');
  }

  if (data && data.facets) {
    populateFacets(data.facets);
    renderQuickQueries(data.facets);
  }
  if (!partial) syncUrl(query);
}

async function loadAgentStatus() {
  try {
    const data = await fetchJson('/agent/status');
    if (data && typeof data.model === 'string' && data.model) state.agentModel = data.model;
  } catch (_) {
    // The model name is optional decoration; the agent response still works.
  }
  const node = ui.agentPanel.querySelector('.agent-model');
  if (node && state.agentModel) node.textContent = state.agentModel;
}

function setMode(mode) {
  if (state.mode === mode) return;
  state.mode = mode;
  const agent = mode === 'agent';

  ui.shell.classList.toggle('agent-mode', agent);
  ui.brandLabel.textContent = agent ? 'EAR / AGENT' : 'EAR / SEARCH';
  ui.modeSearch.classList.toggle('active', !agent);
  ui.modeAgent.classList.toggle('active', agent);
  ui.modeSearch.setAttribute('aria-pressed', agent ? 'false' : 'true');
  ui.modeAgent.setAttribute('aria-pressed', agent ? 'true' : 'false');

  // Mode change supersedes every pending request and timer.
  clearTimeout(state.searchTimer);
  clearTimeout(state.suggestTimer);
  clearTimeout(state.filterTimer);
  ++state.generation;
  if (state.controller) {
    state.controller.abort();
    state.controller = null;
  }
  hideSuggestions();

  ui.loading.hidden = true;
  ui.error.hidden = true;
  ui.results.replaceChildren();
  state.hasResults = false;
  ui.empty.hidden = true;
  renderExplanation(null);
  clearAgentUI();

  if (agent) {
    loadAgentStatus();
    setMeta('Введите запрос для EAR Agent.');
    if (queryValue().length >= MIN_QUERY) performSearch(false);
  } else {
    performSearch(false);
  }
}

// -------------------------------------------------------------- suggestions

function hideSuggestions() {
  state.suggestionGeneration += 1;
  if (state.suggestionController) state.suggestionController.abort();
  ui.suggestions.hidden = true;
  ui.suggestions.replaceChildren();
  ui.input.setAttribute('aria-expanded', 'false');
  state.suggestions = [];
  state.active = -1;
}

function setActive(index) {
  if (!state.suggestions.length) return;
  state.active = (index + state.suggestions.length) % state.suggestions.length;
  const options = ui.suggestions.querySelectorAll('.suggestion');
  options.forEach((option, i) => {
    const active = i === state.active;
    option.classList.toggle('active', active);
    option.setAttribute('aria-selected', active ? 'true' : 'false');
  });
  if (options[state.active]) options[state.active].scrollIntoView({ block: 'nearest' });
}

function renderSuggestions() {
  if (!state.suggestions.length) {
    hideSuggestions();
    return;
  }
  const fragment = document.createDocumentFragment();
  state.suggestions.forEach((item, index) => {
    const button = el('button', 'suggestion');
    button.type = 'button';
    button.id = `suggestion-${index}`;
    button.setAttribute('role', 'option');
    button.setAttribute('aria-selected', 'false');
    button.appendChild(svgIcon('search'));
    button.appendChild(el('span', 'suggestion-label', item.text));
    button.appendChild(svgIcon('insert'));
    button.addEventListener('click', () => selectSuggestion(index));
    button.addEventListener('mouseenter', () => setActive(index));
    fragment.appendChild(button);
  });
  ui.suggestions.replaceChildren(fragment);
  ui.suggestions.hidden = false;
  ui.input.setAttribute('aria-expanded', 'true');
  state.active = -1;
}

function selectSuggestion(index) {
  const item = state.suggestions[index];
  if (!item) return;
  ui.input.value = item.text;
  ui.clear.hidden = false;
  hideSuggestions();
  clearTimeout(state.searchTimer);
  clearTimeout(state.suggestTimer);
  // Selecting a variant is a completed search, not another keystroke.
  performSearch(false);
}

async function loadSuggestions(query) {
  const generation = ++state.suggestionGeneration;
  if (state.suggestionController) state.suggestionController.abort();
  const controller = new AbortController();
  state.suggestionController = controller;
  try {
    const data = await fetchJson('/suggest?q=' + encodeURIComponent(query), controller.signal);
    if (generation !== state.suggestionGeneration || queryValue() !== query) return;
    const seen = new Set();
    const items = [];
    for (const entry of (Array.isArray(data.suggestions) ? data.suggestions : [])) {
      const text = String(entry && entry.text ? entry.text : '').trim();
      const key = text.toLowerCase();
      if (!text || seen.has(key)) continue;
      seen.add(key);
      items.push({ text });
      if (items.length === MAX_SUGGESTIONS) break;
    }
    state.suggestions = items;
    renderSuggestions();
  } catch (error) {
    if (error && error.name === 'AbortError') return;
    if (generation !== state.suggestionGeneration) return;
    hideSuggestions();
  }
}

function scheduleSuggestions() {
  clearTimeout(state.suggestTimer);
  const query = queryValue();
  if (query.length < MIN_QUERY || state.composing) {
    hideSuggestions();
    return;
  }
  state.suggestTimer = setTimeout(() => loadSuggestions(query), DEBOUNCE_MS);
}

function onQueryChanged() {
  ui.clear.hidden = ui.input.value.length === 0;
  if (state.composing) return;
  const query = queryValue();
  scheduleSuggestions();
  if (query.length >= MIN_QUERY) {
    scheduleSearch(true);
    return;
  }
  // Below the search threshold: cancel in-flight work and clear any results
  // so an old answer can never reappear as an answer to the short query.
  clearTimeout(state.searchTimer);
  state.generation += 1;
  if (state.controller) {
    state.controller.abort();
    state.controller = null;
  }
  ui.loading.hidden = true;
  ui.results.replaceChildren();
  state.hasResults = false;
  ui.empty.hidden = true;
  ui.error.hidden = true;
  renderExplanation(null);
  clearAgentUI();
  setMeta(query ? `Введите ещё ${MIN_QUERY - query.length} символа для поиска.` : (state.mode === 'agent'
    ? 'Введите запрос для EAR Agent.'
    : 'Введите запрос, чтобы увидеть товары из каталога.'));
}

// -------------------------------------------------------------- product view

function media(imageUrl, title, className) {
  const box = el('div', className);
  fillImage(box, imageUrl, title);
  return box;
}

function renderProduct(data) {
  const fragment = document.createDocumentFragment();
  const product = data.product || {};
  const modalTitle = el('h2', '', product.title || `Товар ${product.doc_id}`);
  modalTitle.id = 'modal-title';
  fragment.appendChild(modalTitle);
  fragment.appendChild(el('p', 'modal-subtitle', [product.vendor, product.category].filter(Boolean).join(' · ')));

  const hero = el('div', 'modal-hero');
  hero.appendChild(media(product.picture, product.title, 'modal-hero-media'));
  const facts = el('div', 'modal-facts');
  const rows = [
    ['Цена', product.price ? humanizePrice(product.price) : 'Уточняется'],
    ['Артикул', product.sku || '—'],
    ['Наличие', product.availability || '—'],
  ];
  for (const [label, value] of rows) {
    const row = el('div', 'modal-fact');
    row.appendChild(el('span', '', label));
    row.appendChild(el('span', '', value));
    facts.appendChild(row);
  }
  if (Array.isArray(product.matched)) {
    for (const match of product.matched.slice(0, 6)) {
      const row = el('div', 'modal-fact');
      row.appendChild(el('span', '', match.key));
      row.appendChild(el('span', '', match.value));
      facts.appendChild(row);
    }
  }
  const url = safeHttpUrl(product.url);
  if (url) {
    const link = el('a', 'link-button', 'Открыть на сайте ↗');
    link.href = url;
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
    facts.appendChild(link);
  }
  hero.appendChild(facts);
  fragment.appendChild(hero);

  fragment.appendChild(el('h3', 'related-title', 'Связанные товары'));
  const related = Array.isArray(data.related) ? data.related : [];
  if (related.length) {
    const grid = el('div', 'related-grid');
    for (const item of related) {
      const thing = item.card || item;
      const mini = el('article', 'product-item');
      const picture = el('button', 'product-image');
      picture.type = 'button';
      picture.disabled = true;
      fillImage(picture, thing.picture, thing.title);
      mini.appendChild(picture);
      const body = el('div', 'product-info');
      body.appendChild(el('div', 'product-title', thing.title || `Товар ${thing.doc_id}`));
      if (thing.price) body.appendChild(el('div', 'product-price', humanizePrice(thing.price)));
      mini.appendChild(body);
      grid.appendChild(mini);
    }
    fragment.appendChild(grid);
  } else {
    fragment.appendChild(el('p', 'related-note', data.related_note || 'Подтверждённых связей для этого товара нет.'));
  }
  ui.modalBody.replaceChildren(fragment);
}

async function openProduct(id) {
  if (!id && id !== 0) return;
  try {
    const params = new URLSearchParams({ id: String(id), session_id: state.sessionId });
    const data = await fetchJson('/product?' + params.toString());
    renderProduct(data);
    ui.modal.hidden = false;
    ui.closeModal.focus();
  } catch (error) {
    showError(error && error.message ? error.message : String(error));
  }
}

function closeProduct() {
  ui.modal.hidden = true;
  ui.modalBody.replaceChildren();
  ui.input.focus();
}

function closeFilters() {
  ui.filters.hidden = true;
  ui.filtersToggle.setAttribute('aria-expanded', 'false');
}

// -------------------------------------------------------------------- wiring

ui.form.addEventListener('submit', (event) => {
  event.preventDefault();
  hideSuggestions();
  clearTimeout(state.searchTimer);
  clearTimeout(state.suggestTimer);
  performSearch(false);
});

ui.input.addEventListener('input', onQueryChanged);
ui.input.addEventListener('paste', () => queueMicrotask(onQueryChanged));
ui.input.addEventListener('cut', () => queueMicrotask(onQueryChanged));
ui.input.addEventListener('keyup', (event) => {
  if ((event.key === 'Backspace' || event.key === 'Delete') && !state.composing) onQueryChanged();
});
ui.input.addEventListener('compositionstart', () => {
  state.composing = true;
  clearTimeout(state.searchTimer);
  hideSuggestions();
});
ui.input.addEventListener('compositionend', () => {
  state.composing = false;
  queueMicrotask(onQueryChanged);
});
ui.input.addEventListener('keydown', (event) => {
  if (state.composing || event.isComposing || event.keyCode === 229) return;
  const open = !ui.suggestions.hidden && state.suggestions.length > 0;
  if (!open) {
    if (event.key === 'Escape') hideSuggestions();
    return;
  }
  if (event.key === 'ArrowDown') {
    event.preventDefault();
    setActive(state.active + 1);
  } else if (event.key === 'ArrowUp') {
    event.preventDefault();
    setActive(state.active - 1);
  } else if (event.key === 'Enter' && state.active >= 0) {
    event.preventDefault();
    selectSuggestion(state.active);
  } else if (event.key === 'Escape') {
    event.preventDefault();
    hideSuggestions();
  }
});

ui.clear.addEventListener('click', () => {
  ui.input.value = '';
  ui.clear.hidden = true;
  hideSuggestions();
  clearTimeout(state.searchTimer);
  clearTimeout(state.suggestTimer);
  ++state.generation;
  if (state.controller) state.controller.abort();
  ui.loading.hidden = true;
  ui.results.replaceChildren();
  state.hasResults = false;
  ui.empty.hidden = true;
  ui.error.hidden = true;
  renderExplanation(null);
  clearAgentUI();
  setMeta(state.mode === 'agent' ? 'Введите запрос для EAR Agent.' : 'Введите запрос, чтобы увидеть товары из каталога.');
  ui.input.focus();
});

ui.modeSearch.addEventListener('click', () => setMode('search'));
ui.modeAgent.addEventListener('click', () => setMode('agent'));

ui.retry.addEventListener('click', () => {
  ui.error.hidden = true;
  performSearch(false);
});

document.addEventListener('click', (event) => {
  const target = event.target;
  if (!ui.suggestions.hidden && !ui.form.contains(target) && !ui.suggestions.contains(target)) hideSuggestions();
  if (!ui.filters.hidden && !ui.filters.contains(target) && !ui.filtersToggle.contains(target)) closeFilters();
});

for (const control of [ui.brand, ui.type, ui.available, ui.sort]) {
  control.addEventListener('change', () => {
    clearTimeout(state.filterTimer);
    state.filterTimer = setTimeout(() => performSearch(false), DEBOUNCE_MS);
  });
}
for (const control of [ui.min, ui.max]) {
  control.addEventListener('input', () => {
    clearTimeout(state.filterTimer);
    state.filterTimer = setTimeout(() => performSearch(false), 250);
  });
}

ui.resetFilters.addEventListener('click', () => {
  ui.brand.value = '';
  ui.type.value = '';
  ui.available.checked = false;
  ui.min.value = '';
  ui.max.value = '';
  ui.sort.value = 'relevance';
  clearTimeout(state.filterTimer);
  performSearch(false);
});

ui.filtersToggle.addEventListener('click', () => {
  const open = ui.filters.hidden;
  ui.filters.hidden = !open;
  ui.filtersToggle.setAttribute('aria-expanded', open ? 'true' : 'false');
});

ui.closeModal.addEventListener('click', closeProduct);
ui.modal.addEventListener('click', (event) => {
  if (event.target && event.target.dataset.closeModal) closeProduct();
});
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && !ui.modal.hidden) closeProduct();
});

window.addEventListener('popstate', () => {
  const params = new URLSearchParams(location.search);
  ui.input.value = params.get('q') || '';
  ui.brand.value = params.get('brand') || '';
  ui.type.value = params.get('type') || '';
  ui.available.checked = params.get('available') === '1';
  ui.min.value = params.get('min') || '';
  ui.max.value = params.get('max') || '';
  ui.sort.value = params.get('sort') || 'relevance';
  ui.clear.hidden = ui.input.value.length === 0;
  if (ui.input.value) {
    scheduleSuggestions();
    scheduleSearch(true);
  } else {
    performSearch(false);
  }
});

// Initial load: an empty query still returns facets for the filter popover.
{
  const params = new URLSearchParams(location.search);
  ui.input.value = params.get('q') || '';
  ui.brand.value = params.get('brand') || '';
  ui.type.value = params.get('type') || '';
  ui.available.checked = params.get('available') === '1';
  ui.min.value = params.get('min') || '';
  ui.max.value = params.get('max') || '';
  ui.sort.value = params.get('sort') || 'relevance';
  ui.clear.hidden = ui.input.value.length === 0;
  if (ui.input.value) {
    scheduleSuggestions();
    scheduleSearch(true);
  } else {
    performSearch(false);
  }
}
