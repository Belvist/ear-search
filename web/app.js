'use strict';

const form = document.getElementById('search-form');
const input = document.getElementById('q');
const results = document.getElementById('results');
const meta = document.getElementById('meta');
const empty = document.getElementById('empty');

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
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

function card(hit) {
  const article = el('article', 'card');
  const media = el('div', 'card-media');

  const picture = safeHttpUrl(hit.picture);
  if (picture) {
    const img = el('img');
    img.alt = hit.title || '';
    img.loading = 'lazy';
    img.src = picture;
    img.onerror = () => { img.remove(); media.appendChild(el('div', 'placeholder', '▧')); };
    media.appendChild(img);
  } else {
    media.appendChild(el('div', 'placeholder', '▧'));
  }

  const availability = hit.availability || (hit.price ? 'В каталоге' : 'Уточняйте цену');
  media.appendChild(el('span', 'badge' + (hit.price ? '' : ' out'), availability));
  article.appendChild(media);

  const body = el('div', 'card-body');
  if (hit.vendor) body.appendChild(el('div', 'vendor', hit.vendor));
  const title = el('h2', 'title', hit.title || `Товар ${hit.doc_id}`);
  const url = safeHttpUrl(hit.url);
  if (url) {
    const link = el('a');
    link.href = url;
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
    link.appendChild(title);
    body.appendChild(link);
  } else {
    body.appendChild(title);
  }
  if (hit.sku) body.appendChild(el('div', 'sku', `Артикул: ${hit.sku}`));
  if (hit.category) body.appendChild(el('div', 'category', hit.category));
  body.appendChild(el('div', 'price', hit.price || 'Цена уточняется'));
  article.appendChild(body);
  return article;
}

async function search(query) {
  results.replaceChildren();
  meta.textContent = '';
  empty.hidden = true;

  if (!query) {
    meta.textContent = 'Введите запрос, чтобы увидеть товары из каталога.';
    return;
  }

  meta.textContent = 'Поиск…';
  try {
    const response = await fetch('/search?q=' + encodeURIComponent(query));
    if (!response.ok) throw new Error('HTTP ' + response.status);
    const data = await response.json();
    const hits = data.hits || [];

    meta.replaceChildren(
      document.createTextNode('Результаты по запросу «'),
      el('strong', '', data.query),
      document.createTextNode(`» · ${hits.length}`)
    );

    if (!hits.length) {
      empty.hidden = false;
      return;
    }
    results.append(...hits.map(card));
  } catch (error) {
    meta.textContent = 'Ошибка поиска: ' + error.message;
  }
}

form.addEventListener('submit', (event) => {
  event.preventDefault();
  const query = input.value.trim();
  const url = query ? '?q=' + encodeURIComponent(query) : location.pathname;
  history.replaceState(null, '', url);
  search(query);
});

const initial = new URLSearchParams(location.search).get('q') || '';
input.value = initial;
search(initial);
