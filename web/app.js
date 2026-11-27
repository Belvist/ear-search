'use strict';

// Search-as-you-type storefront. Every product on the page comes from the
// server: this file never contains a catalogue, prices or product photos.

const DEBOUNCE_MS = 120;
const MIN_QUERY = 2;

const ui = {
  form: document.getElementById('search-form'),
  input: document.getElementById('q'),
  clear: document.getElementById('clear-q'),
  suggestions: document.getElementById('suggestions'),
  results: document.getElementById('results'),
  meta: document.getElementById('meta'),
  intro: document.getElementById('intro'),
  explanation: document.getElementById('explanation'),
  error: document.getElementById('error'),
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
  ui.error.textContent = 'Не удалось выполнить запрос: ' + message;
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

// ------------------------------------------------------------------ cards

function media(imageUrl, title, className) {
  const box = el('div', className || 'card-media');
  const url = safeHttpUrl(imageUrl);
  if (url) {
    const img = el('img');
    img.alt = title || '';
    img.loading = 'lazy';
    img.src = url;
    img.onerror = () => { img.remove(); box.appendChild(el('div', 'media-placeholder', '▧')); };
    box.appendChild(img);
  } else {
    box.appendChild(el('div', 'media-placeholder', '▧'));
  }
  return box;
}

function card(hit, query) {
  const article = el('article', 'card');
  article.dataset.docId = hit.doc_id;

  const picture = media(hit.picture, hit.title);
  if (hit.availability) {
    const out = !/в наличии/i.test(hit.availability);
    picture.appendChild(el('span', 'badge' + (out ? ' out' : ''), hit.availability));
  }
  article.appendChild(picture);

  const body = el('div', 'card-body');
  if (hit.vendor) body.appendChild(el('div', 'vendor', hit.vendor));

  const heading = el('h2', 'card-title');
  const url = safeHttpUrl(hit.url);
  if (url) {
    const link = el('a', '', hit.title || `Товар ${hit.doc_id}`);
    link.href = url;
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
    heading.appendChild(link);
  } else {
    appendHighlighted(heading, hit.title || `Товар ${hit.doc_id}`, query);
  }
  body.appendChild(heading);

  if (hit.sku) body.appendChild(el('div', 'sku', `Артикул: ${hit.sku}`));
  if (hit.category) body.appendChild(el('div', 'category', hit.category));

  if (Array.isArray(hit.matched) && hit.matched.length) {
    const chips = el('div', 'attributes');
    for (const match of hit.matched.slice(0, 4)) {
      const chip = el('span', 'attribute-chip');
      chip.appendChild(el('b', '', match.key + ': '));
      appendHighlighted(chip, match.value, query);
      chips.appendChild(chip);
    }
    body.appendChild(chips);
  }

  const priceText = hit.price || 'Цена уточняется';
  body.appendChild(el('div', 'price' + (hit.price ? '' : ' muted'), priceText));

  const footer = el('div', 'card-footer');
  const details = el('button', 'details-button', 'Подробнее');
  details.type = 'button';
  details.addEventListener('click', () => openProduct(hit.doc_id));
  footer.appendChild(details);
  if (url) {
    const external = el('a', 'external-link', 'На сайт ↗');
    external.href = url;
    external.target = '_blank';
    external.rel = 'noopener noreferrer';
    footer.appendChild(external);
  }
  body.appendChild(footer);
  article.appendChild(body);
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
    fragment.appendChild(el('option', '', label));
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

function renderExplanation(explanation, query) {
  const items = explanation && Array.isArray(explanation.items) ? explanation.items : [];
  if (!items.length) {
    ui.explanation.hidden = true;
    ui.explanation.replaceChildren();
    return;
  }
  const fragment = document.createDocumentFragment();
  for (const item of items) {
    const chip = el('span', 'explain-chip');
    chip.appendChild(el('b', '', item.title || 'Запрос'));
    chip.appendChild(document.createTextNode(' ' + (item.detail || '')));
    fragment.appendChild(chip);
  }
  ui.explanation.replaceChildren(fragment);
  ui.explanation.hidden = false;
}

function render(data, query, partial) {
  const hits = Array.isArray(data.hits) ? data.hits : [];
  const fragment = document.createDocumentFragment();
  for (const hit of hits) fragment.appendChild(card(hit, query));
  // One atomic swap: results are never emptied while a newer request runs.
  ui.results.replaceChildren(fragment);
  state.hasResults = hits.length > 0;
  ui.empty.hidden = hits.length > 0;
  ui.error.hidden = true;
  ui.intro.hidden = Boolean(query);

  if (query && hits.length) {
    setMeta(`Найдено ${hits.length} ${plural(hits.length, 'товар', 'товара', 'товаров')} по запросу «${query}»`);
  } else if (query) {
    setMeta(`По запросу «${query}» ничего не найдено`);
  } else {
    setMeta('Введите запрос, чтобы увидеть товары из каталога.');
  }
  renderExplanation(data.explanation, query);
  populateFacets(data.facets);
  if (!partial) syncUrl(query);
}

function plural(count, one, few, many) {
  const mod100 = count % 100;
  const mod10 = count % 10;
  if (mod100 >= 11 && mod100 <= 14) return many;
  if (mod10 === 1) return one;
  if (mod10 >= 2 && mod10 <= 4) return few;
  return many;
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

  // Keep the previous grid visible; only the status line changes while loading.
  if (!state.hasResults && query) setMeta(partial ? 'Поиск…' : 'Ищем товары…');
  ui.loading.hidden = state.hasResults || !query;

  try {
    const params = searchParams(partial, query);
    const data = await fetchJson('/search?' + params.toString(), controller.signal);
    if (generation !== state.generation) return;
    render(data, query, partial);
  } catch (error) {
    if (error && error.name === 'AbortError') return;
    if (generation !== state.generation) return;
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
    const thumb = media(item.picture || (item.card && item.card.picture), item.text, 'suggestion-thumb');
    const text = el('span', 'suggestion-text');
    text.appendChild(el('span', 'suggestion-title', item.text || (item.card && item.card.title) || ''));
    const metaText = item.vendor || (item.card && item.card.vendor) || item.category || '';
    if (metaText) text.appendChild(el('span', 'suggestion-meta', metaText));
    const price = item.price || (item.card && item.card.price) || '';
    button.appendChild(thumb);
    button.appendChild(text);
    if (price) button.appendChild(el('span', 'suggestion-price', price));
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
  ui.input.value = item.text || '';
  ui.clear.hidden = false;
  hideSuggestions();
  clearTimeout(state.searchTimer);
  // Selecting a suggestion is a completed search, not a keystroke.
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
    state.suggestions = Array.isArray(data.suggestions) ? data.suggestions : [];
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
  } else {
    // Отменяем текущий запрос: иначе старый ответ перерисует результаты
    // после того, как запрос стал короче порога.
    clearTimeout(state.searchTimer);
    state.generation += 1;
    if (state.controller) {
      state.controller.abort();
      state.controller = null;
    }
    setMeta(query ? `Введите ещё ${MIN_QUERY - query.length} символа для поиска.` : 'Введите запрос, чтобы увидеть товары из каталога.');
  }
}

// -------------------------------------------------------------- product view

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
  const url = safeHttpUrl(product.url);
  if (url) {
    const link = el('a', 'details-button', 'Открыть на сайте ↗');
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
      const product = item.card || item;
      const mini = el('article', 'card');
      const picture = media(product.picture, product.title);
      if (product.availability) picture.appendChild(el('span', 'badge', product.availability));
      mini.appendChild(picture);
      const body = el('div', 'card-body');
      body.appendChild(el('h2', 'card-title', product.title || `Товар ${product.doc_id}`));
      if (product.price) body.appendChild(el('div', 'price', product.price));
      if (item.reason) body.appendChild(el('div', 'category', item.reason));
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

// -------------------------------------------------------------------- wiring

ui.form.addEventListener('submit', (event) => {
  event.preventDefault();
  hideSuggestions();
  clearTimeout(state.searchTimer);
  clearTimeout(state.suggestTimer);
  // Enter is an explicit completed search, never a partial keystroke event.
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
  ui.intro.hidden = false;
  ui.error.hidden = true;
  setMeta('Введите запрос, чтобы увидеть товары из каталога.');
  ui.input.focus();
});

document.addEventListener('click', (event) => {
  if (!ui.suggestions.hidden && !ui.form.contains(event.target)) hideSuggestions();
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
  const open = ui.filters.classList.toggle('open');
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
  performSearch(false);
});

// Initial load: empty query still returns facets, so filters are populated
// from the catalogue without hardcoding a single brand or product here.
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
  performSearch(false);
}
