(() => {
  'use strict';

  const $ = id => document.getElementById(id);
  const one = selector => document.querySelector(selector);
  const query = $('query');
  const PAGE = 20;
  const OWNER = 'standardgalactic';
  const LABELS = { lang: 'Language', topic: 'Topic' };
  const count = new Intl.NumberFormat('en');
  const compact = new Intl.NumberFormat('en', {notation: 'compact', maximumFractionDigits: 1});
  const shortDate = new Intl.DateTimeFormat('en-GB', { timeZone: 'UTC', day: 'numeric', month: 'short', year: 'numeric' });
  const stamp = new Intl.DateTimeFormat('en-GB', { timeZone: 'UTC', day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit' });
  const theme = matchMedia('(prefers-color-scheme: dark)');
  let customTheme = false;
  let catalog, matches, pending, copyTimer, alertTimer;
  let picker = '';
  let pickPage = 0;
  const CHOICES = 36;
  const languageOf = r => r.language || 'Unspecified';
  let page = 1;
  const selected = { lang: '', topic: '' };

  function setTheme(dark) {
    document.documentElement.dataset.theme = dark ? 'dark' : 'light';
    $('theme').querySelector('use').setAttribute('href', dark ? '#sun' : '#moon');
    const label = dark ? 'Switch to light mode' : 'Switch to dark mode';
    $('theme').setAttribute('aria-label', label);
    $('theme').title = label;
  }

  setTheme(theme.matches);
  theme.addEventListener('change', e => { if (!customTheme) setTheme(e.matches); });
  $('theme').addEventListener('click', () => {
    customTheme = true;
    setTheme(document.documentElement.dataset.theme !== 'dark');
  });

  function placeholder() {
    query.placeholder = innerWidth < 570 ? 'Search projects' : 'Search names, descriptions and topics';
  }
  placeholder();
  window.addEventListener('resize', placeholder);

  // Fold accents on Latin letters only. Keep punctuation like C++, C# and
  // .NET literal, and preserve meaningful diacritics in other scripts.
  const fold = text => text.normalize('NFKD').toLowerCase()
    .replace(/(\p{Script=Latin})\p{M}+/gu, '$1').replace(/ß/g, 'ss')
    .replace(/ς/g, 'σ').normalize('NFC');
  const compare = (a, b) => a < b ? -1 : a > b ? 1 : 0;
  const text = (s, max) => typeof s === 'string' && s.length <= max;
  const label = s => text(s, 128) && s.trim() !== '';
  function parseDate(s) {
    if (!text(s, 40) || !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z$/.test(s)) return NaN;
    const ms = Date.parse(s);
    return Number.isFinite(ms) && new Date(ms).toISOString().slice(0, 19) === s.slice(0, 19) ? ms : NaN;
  }
  function isRepository(r) {
    return r && typeof r.name === 'string' && /^[a-zA-Z0-9_.-]{1,100}$/.test(r.name)
      && r.name !== '.' && r.name !== '..'
      && (r.description === null || text(r.description, 4096))
      && (r.language === null || label(r.language))
      && Array.isArray(r.topics) && r.topics.length <= 64 && r.topics.every(label)
      && Number.isSafeInteger(r.stars) && r.stars >= 0
      && typeof r.fork === 'boolean' && typeof r.archived === 'boolean'
      && (r.license === null || text(r.license, 256)) && Number.isFinite(parseDate(r.updated_at));
  }

  function prepare(feed) {
    if (feed?.owner !== OWNER || feed.version !== 1 || !Number.isFinite(parseDate(feed.checked_at))
        || !Array.isArray(feed.repositories) || feed.repositories.length > 200000) {
      throw new Error('Invalid catalog');
    }
    const entries = [];
    const seen = new Set();
    const filters = { lang: new Map(), topic: new Map() };
    function add(map, name) {
      if (!map.has(name)) map.set(name, { name, key: fold(name), size: 0 });
      map.get(name).size++;
    }
    for (const r of feed.repositories) {
      if (!isRepository(r)) continue;
      const key = r.name.toLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);
      const topics = [...new Set(r.topics)];
      const language = r.language || '';
      add(filters.lang, languageOf(r));
      for (const topic of topics) add(filters.topic, topic);
      const tags = fold([language, ...topics].join('\n'));
      entries.push({
        r, key, topics, tags, date: Date.parse(r.updated_at),
        index: key + '\n' + tags + '\n' + fold(r.description || '')
      });
    }
    if (!entries.length && feed.repositories.length) throw new Error('No usable records');
    const popular = (a, b) => b.size - a.size || compare(a.key, b.key);
    const languages = (a, b) => Number(a.name === 'Unspecified') - Number(b.name === 'Unspecified') || popular(a,b);
    entries.sort((a,b) => b.r.stars - a.r.stars || b.date - a.date || compare(a.key, b.key));
    return {
      entries, checked: feed.checked_at, skipped: feed.repositories.length - entries.length,
      lang: [...filters.lang.values()].sort(languages),
      topic: [...filters.topic.values()].sort(popular)
    };
  }

  function search() {
    const phrase = fold(query.value.trim());
    const words = [...new Set(phrase.split(/\s+/u).filter(Boolean))];
    const order = $('order').value;
    const rank = order === 'best' && words.length > 0;
    const found = [];
    for (const item of catalog.entries) {
      if (selected.lang && languageOf(item.r) !== selected.lang) continue;
      if (selected.topic && !item.topics.includes(selected.topic)) continue;
      if (words.length && !words.every(word => item.index.includes(word))) continue;
      if (rank) {
        const { key, tags } = item;
        // Exact names always win. Stable ties retain stars, update and name order.
        let score = (key === phrase ? 10000 : key.startsWith(phrase) ? 2000 :
          key.includes(phrase) ? 1000 : tags.includes(phrase) ? 400 :
          item.index.includes(phrase) ? 100 : 0);
        for (const word of words) {
          if (key.startsWith(word)) score += 32;
          else if (key.includes(word)) score += 20;
          else if (tags.includes(word)) score += 12;
        }
        item.score = score;
      }
      found.push(item);
    }
    if (rank) found.sort((a,b) => b.score - a.score);
    else if (order === 'recent') found.sort((a,b) => b.date - a.date);
    else if (order === 'name') found.sort((a,b) => compare(a.key, b.key));
    return found;
  }

  function updateURL(push) {
    const url = new URL(location.href);
    url.search = '';
    url.hash = '';
    const params = url.searchParams;
    if (query.value.trim()) params.set('q', query.value.trim());
    if (selected.lang) params.set('lang', selected.lang);
    if (selected.topic) params.set('topic', selected.topic);
    if ($('order').value !== 'best') params.set('sort', $('order').value);
    if (page > 1) params.set('page', String(page));
    if (url.href === location.href) return;
    history[push ? 'pushState' : 'replaceState'](null, '', url);
  }

  function restore() {
    const p = new URLSearchParams(location.search);
    query.value = (p.get('q') || '').slice(0, query.maxLength);
    for (const type of Object.keys(selected)) {
      const value = p.get(type);
      selected[type] = label(value) ? value : '';
    }
    $('order').value = ['stars', 'recent', 'name'].includes(p.get('sort')) ? p.get('sort') : 'best';
    const value = p.get('page');
    page = /^\d{1,6}$/.test(value) ? Math.max(1, Number(value)) : 1;
    refresh(false);
  }

  const languageColors = new Map([
    ['Python','blue'], ['TypeScript','blue'], ['Go','blue'], ['CSS','blue'], ['Julia','teal'],
    ['JavaScript','gold'], ['Jupyter Notebook','gold'], ['Rust','rust'], ['Java','rust'],
    ['C++','red'], ['Ruby','red'], ['HTML','red'], ['Shell','green'], ['C','teal'],
    ['TeX','green'], ['Markdown','teal'], ['Kotlin','rust'], ['Lua','blue'], ['Swift','rust']
  ]);

  function project(item) {
    // All feed values are text. The only outbound link uses a fixed origin
    // and owner, with the single ASCII path component checked in prepare().
    const { r, topics, date } = item;
    const el = $('project').content.firstElementChild.cloneNode(true);
    const get = selector => el.querySelector(selector);
    get('.name').textContent = r.name;
    const badge = [r.fork && 'Fork', r.archived && 'Archived'].filter(Boolean).join(' · ');
    get('.badge').textContent = badge;
    get('.badge').hidden = !badge;
    get('.description').textContent = r.description || '';
    get('.lang bdi').textContent = languageOf(r);
    get('.lang i').dataset.color = languageColors.get(r.language) || '';
    get('.stars span').textContent = r.stars < 100000 ? count.format(r.stars) : compact.format(r.stars);
    const unit = r.stars === 1 ? ' star' : ' stars';
    get('.stars .sr').textContent = unit;
    get('.stars').title = count.format(r.stars) + unit;
    get('time').textContent = shortDate.format(date);
    get('time').dateTime = r.updated_at;
    get('time').title = stamp.format(date) + ' UTC';
    get('.license').textContent = r.license && r.license !== 'NOASSERTION' ? 'License · ' + r.license : 'License not specified';
    get('a').href = 'https://github.com/standardgalactic/' + r.name;
    get('a').setAttribute('aria-label', 'View ' + r.name + ' on GitHub (opens in a new tab)');
    const tags = get('.topics');
    for (const topic of topics) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = topic;
      button.dir = 'auto';
      button.setAttribute('aria-label', 'Filter by topic ' + topic);
      button.addEventListener('click', () => {
        selected.topic = topic;
        refresh(true);
        focusResults();
      });
      tags.append(button);
    }
    return el;
  }

  function focusResults() {
    $('results').focus({ preventScroll: true });
    $('results').scrollIntoView({ block: 'start' });
  }

  function message(title, body, action, callback) {
    $('results').textContent = title;
    one('#message p').textContent = body;
    $('recover').textContent = action;
    $('recover').onclick = callback;
    $('message').hidden = false;
    $('table').hidden = true;
    $('pages').hidden = true;
  }

  function reset() {
    query.value = '';
    selected.lang = selected.topic = '';
    $('order').value = 'best';
    refresh(true);
    query.focus();
  }

  function showPage(push) {
    const total = matches.length;
    const last = Math.max(1, Math.ceil(total / PAGE));
    page = Math.min(Math.max(page, 1), last);
    $('share').hidden = true;
    clearTimeout(copyTimer);
    $('copy').lastChild.nodeValue = 'Copy link';
    updateURL(push);
    const summary = count.format(total) + (total === 1 ? ' project' : ' projects');
    $('results').textContent = summary;
    const first = (page - 1) * PAGE;
    const list = document.createDocumentFragment();
    for (const item of matches.slice(first, first + PAGE)) list.append(project(item));
    $('rows').replaceChildren(list);
    $('message').hidden = true;
    $('table').hidden = false;
    $('pages').hidden = last <= 1;
    $('page').max = String(last);
    $('page').value = String(page);
    $('pageTotal').textContent = 'of ' + count.format(last);
    $('prev').disabled = page === 1;
    $('nextPage').disabled = page === last;
    if (!catalog.entries.length) {
      message('No projects yet', 'The latest catalog has no public projects. Try checking again later.', 'Check again', load);
    } else if (!total) {
      message('No matches', 'Try fewer words, check your spelling or remove a filter.', 'Show all projects', reset);
    }
    clearTimeout(alertTimer);
    alertTimer = setTimeout(() => {
      $('announcer').textContent = total ? summary + (last > 1 ? ', page ' + page + ' of ' + last : '') : $('results').textContent;
    }, 180);
  }

  function refresh(firstPage) {
    cancelAnimationFrame(pending);
    closePicker(false);
    if (firstPage) page = 1;
    $('clear').hidden = !query.value;
    one('kbd').hidden = !!query.value;
    $('reset').hidden = !selected.lang && !selected.topic && $('order').value === 'best';
    for (const type of Object.keys(selected)) {
      const value = selected[type];
      const button = $(type);
      button.querySelector('span').textContent = value || LABELS[type];
      button.classList.toggle('selected', !!value);
      button.setAttribute('aria-label', LABELS[type] + (value ? ', ' + value : ', all'));
      button.title = value || LABELS[type];
    }
    matches = search();
    showPage(false);
  }

  function go(target) {
    page = target;
    showPage(true);
    focusResults();
  }

  function closePicker(restoreFocus) {
    if (!picker) return;
    const from = $(picker);
    from.setAttribute('aria-expanded', 'false');
    $('picker').hidden = true;
    picker = '';
    if (restoreFocus) from.focus();
  }

  function choose(value) {
    selected[picker] = value;
    closePicker(true);
    refresh(true);
  }

  function pickList() {
    const term = fold($('pickQuery').value.trim());
    const options = catalog[picker];
    const hits = term ? options.filter(option => option.key.includes(term)) : options;
    if (term) {
      // A rare exact topic must still be reachable among thousands of partial hits.
      const raw = $('pickQuery').value.trim();
      const score = x => x.name === raw ? 3 : x.key === term ? 2 : x.key.startsWith(term) ? 1 : 0;
      hits.sort((a,b) => score(b) - score(a));
    }
    const first = pickPage * CHOICES;
    const part = hits.slice(first, first + CHOICES);
    const list = document.createDocumentFragment();
    function option(name, size, value) {
      const button = document.createElement('button');
      button.type = 'button';
      button.setAttribute('aria-pressed', String(value === selected[picker]));
      const label = document.createElement('span');
      label.textContent = name;
      label.dir = 'auto';
      const total = document.createElement('span');
      total.textContent = count.format(size);
      button.append(label, total);
      button.addEventListener('click', () => choose(value));
      list.append(button);
    }
    if (!term) option(picker === 'lang' ? 'All languages' : 'All topics', catalog.entries.length, '');
    for (const entry of part) option(entry.name, entry.size, entry.name);
    $('choices').replaceChildren(list);
    $('choices').scrollTop = 0;
    const paged = hits.length > CHOICES;
    $('pickPrev').hidden = $('pickNext').hidden = !paged;
    $('pickPrev').disabled = pickPage === 0;
    $('pickNext').disabled = first + part.length >= hits.length;
    $('pickHint').textContent = !hits.length ? 'No choices found.' : paged
      ? count.format(first + 1) + '–' + count.format(first + part.length) + ' of ' + count.format(hits.length) : '';
  }

  function movePicker(step) {
    pickPage += step;
    pickList();
    // Keep focus inside the picker even if the last page disabled Next.
    const items = $('choices').children;
    (items[$('pickQuery').value.trim() ? 0 : 1] || items[0])?.focus({preventScroll: true});
    $('picker').scrollIntoView({block:'nearest'});
  }

  function openPicker(type) {
    const same = picker === type;
    closePicker(false);
    if (same) return;
    picker = type;
    pickPage = 0;
    $(picker).setAttribute('aria-expanded', 'true');
    $('picker').dataset.type = picker;
    $('picker').hidden = false;
    $('pickQuery').value = '';
    $('pickQuery').placeholder = type === 'lang' ? 'Find a language' : 'Find a topic';
    $('pickLabel').textContent = type === 'lang' ? 'Filter by language' : 'Filter by topic';
    pickList();
    $('pickQuery').focus({preventScroll: true});
    $('picker').scrollIntoView({block:'nearest'});
  }

  $('lang').addEventListener('click', () => openPicker('lang'));
  $('topic').addEventListener('click', () => openPicker('topic'));
  $('closePicker').addEventListener('click', () => closePicker(true));
  $('pickQuery').addEventListener('input', () => {pickPage = 0; pickList();});
  $('pickPrev').addEventListener('click', () => movePicker(-1));
  $('pickNext').addEventListener('click', () => movePicker(1));
  $('picker').addEventListener('keydown', event => {
    if (event.isComposing) return;
    const current = document.activeElement;
    const first = $('choices').firstElementChild;
    if (event.key === 'Enter' && current === $('pickQuery')) {
      event.preventDefault();
      first?.click();
    } else if (event.key === 'ArrowDown' && (current === $('pickQuery') || $('choices').contains(current))) {
      event.preventDefault();
      (current === $('pickQuery') ? first : current.nextElementSibling)?.focus();
    } else if (event.key === 'ArrowUp' && $('choices').contains(current)) {
      event.preventDefault();
      (current.previousElementSibling || $('pickQuery')).focus();
    }
  });

  for (const event of ['pointerdown', 'focusin']) {
    document.addEventListener(event, e => {
      if (picker && !$('picker').contains(e.target) && !$(picker).contains(e.target)) closePicker(false);
    });
  }
  document.addEventListener('keydown', e => {
    if (e.isComposing || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'Escape' && picker) {
      e.preventDefault();
      closePicker(true);
    } else if (e.key === '/' && !e.target.matches('input,select,textarea') && !query.disabled) {
      e.preventDefault();
      closePicker(false);
      query.focus();
    }
  });
  function requestSearch(e) {
    if (e.isComposing) return;
    cancelAnimationFrame(pending);
    pending = requestAnimationFrame(() => refresh(true));
  }
  query.addEventListener('input', requestSearch);
  query.addEventListener('compositionend', requestSearch);
  $('finder').addEventListener('submit', e => {
    e.preventDefault();
    if (!catalog || picker) return;
    refresh(true);
    focusResults();
  });
  $('clear').addEventListener('click', () => {query.value = ''; refresh(true); query.focus();});
  $('reset').addEventListener('click', reset);
  $('order').addEventListener('change', () => refresh(true));
  $('prev').addEventListener('click', () => go(page - 1));
  $('nextPage').addEventListener('click', () => go(page + 1));
  $('jump').addEventListener('submit', e => {
    e.preventDefault();
    if ($('jump').reportValidity()) go($('page').valueAsNumber);
  });
  one('footer a').addEventListener('click', e => {
    e.preventDefault();
    if (!query.disabled) query.focus();
    window.scrollTo(0, 0);
  });
  window.addEventListener('popstate', () => { if (catalog) restore(); });

  $('copy').addEventListener('click', async () => {
    const url = location.href;
    try {
      await navigator.clipboard.writeText(url);
      if (url !== location.href) return;
      $('copy').lastChild.nodeValue = 'Copied';
      $('announcer').textContent = 'Link copied';
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => { $('copy').lastChild.nodeValue = 'Copy link'; }, 2200);
    } catch {
      if (url !== location.href) return;
      $('share').hidden = false;
      $('shareURL').value = url;
      $('shareURL').select();
      $('shareURL').focus();
    }
  });

  function notice() {
    const notes = [];
    if (catalog) {
      if (!navigator.onLine) notes.push('You’re offline. You can still search this open catalog. GitHub links need a connection.');
      if (Date.now() - Date.parse(catalog.checked) > 7 * 86400000) notes.push('This catalog is more than a week old. Recent changes may be missing.');
      if (catalog.skipped) notes.push('Some project records could not be displayed.');
    }
    $('notice').hidden = !notes.length;
    $('notice').textContent = notes.join(' ');
  }

  window.addEventListener('offline', notice);
  window.addEventListener('online', notice);

  async function load() {
    $('listing').setAttribute('aria-busy', 'true');
    cancelAnimationFrame(pending);
    closePicker(false);
    catalog = undefined;
    for (const id of ['query','lang','topic']) $(id).disabled = true;
    for (const id of ['clear','reset','notice','share']) $(id).hidden = true;
    one('.checked').hidden = one('.actions').hidden = true;
    $('intro').textContent = 'Explore public repositories on GitHub.';
    $('results').textContent = 'Loading projects…';
    $('message').hidden = true;
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 30000);
    try {
      const response = await fetch('./catalog.json', {
        mode:'same-origin', cache:'no-cache', credentials:'omit', redirect:'error', signal: controller.signal
      });
      if (!response.ok) throw new Error('Catalog unavailable');
      catalog = prepare(await response.json());
      const checked = Date.parse(catalog.checked);
      $('checked').dateTime = catalog.checked;
      $('checked').textContent = stamp.format(checked) + ' UTC';
      one('.checked').hidden = false;
      $('intro').textContent = 'Search ' + count.format(catalog.entries.length) +
        (catalog.entries.length === 1 ? ' public repository' : ' public repositories') + ' on GitHub.';
      for (const id of ['query','lang','topic']) $(id).disabled = false;
      one('.actions').hidden = false;
      notice();
      restore();
    } catch {
      message(navigator.onLine ? 'Couldn’t load the catalog' : 'You’re offline',
        navigator.onLine ? 'Check your connection and try again. The catalog may be temporarily unavailable.' :
          'Connect to the internet, then try loading the catalog again.', 'Try again', load);
      $('announcer').textContent = $('results').textContent;
    } finally {
      clearTimeout(timeout);
      $('listing').setAttribute('aria-busy', 'false');
    }
  }

  load();
})();
