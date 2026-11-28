'use strict';

// Search-as-you-type UI. Every suggestion, product and price comes from the
// same-origin API; this file contains no catalogue data of its own.

const DEBOUNCE_MS = 120;
const MIN_QUERY = 2;
const MAX_SUGGESTIONS = 5;

const ui = {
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
};

// ---------------------------------------------------------------- utility

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = String(text);
  return node;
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
  ui.errorText.textContent = 'Не удалось выполнить запрос: ' + message;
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

function card(hit, query) {
  const article = el('article', 'product-item');
  article.dataset.docId = hit.doc_id;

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

  const priceText = hit.price || 'Цена уточняется';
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
  for (const hit of hits) fragment.appendChild(card(hit, query));
  // One atomic swap: the grid is never emptied while a newer request runs.
  ui.results.replaceChildren(fragment);
  state.hasResults = hits.length > 0;
  ui.empty.hidden = !query || hits.length > 0;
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
  if (!partial) syncUrl(query);
}

async function fetchJson(url, signal) {
  const response = await fetch(url, { signal, headers: { Accept: 'application/json' } });
  if (!response.ok) throw new Error('HTTP ' + response.status);
  return response.json();
}

async function performSearch(partial) {
  const query = queryValue();
  const generation = ++state.generation;
  if (state.controller) state.controller.abort();
  const controller = new AbortController();
  state.controller = controller;

  ui.loading.hidden = !query;
  if (query) setMeta('Ищем…');

  try {
    const params = searchParams(partial, query);
    const data = await fetchJson('/search?' + params.toString(), controller.signal);
    if (generation !== state.generation || queryValue() !== query) return;
    render(data, query, partial);
  } catch (error) {
    // Aborted requests are a normal consequence of typing, not an error.
    if (error && error.name === 'AbortError') return;
    if (generation !== state.generation) return;
    // Never leave an older answer on screen under the failed query.
    ui.results.replaceChildren();
    state.hasResults = false;
    ui.empty.hidden = true;
    renderExplanation(null);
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
  setMeta(query ? `Введите ещё ${MIN_QUERY - query.length} символа для поиска.` : 'Введите запрос, чтобы увидеть товары из каталога.');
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
    ['Цена', product.price || 'Уточняется'],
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
      if (thing.price) body.appendChild(el('div', 'product-price', thing.price));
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
  setMeta('Введите запрос, чтобы увидеть товары из каталога.');
  ui.input.focus();
});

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
