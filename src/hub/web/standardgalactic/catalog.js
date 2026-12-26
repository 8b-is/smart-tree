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
  const themeKey = 'standardgalactic.theme';
  let preference;
  try { preference = localStorage.getItem(themeKey); } catch { /* Storage can be disabled. */ }
  let customTheme = preference === 'dark' || preference === 'light';
  const forks = $('hideForks');
  const recent = one('#order option[value="recent"]');
  const pushHeading = one('.columns > :nth-child(4)');
  let catalog, matches, pending, copyTimer, alertTimer;
  let picker = '';
  let submitWhenReady = false;
  let editing = false;
  const compactFilters = matchMedia('(max-width: 610px)');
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

  setTheme(customTheme ? preference === 'dark' : theme.matches);
  pushHeading.textContent = 'Pushed';
  pushHeading.title = 'Last push to this repository, including any sync from its parent';
  recent.textContent = 'Last push';
  theme.addEventListener('change', e => { if (!customTheme) setTheme(e.matches); });
  $('theme').addEventListener('click', () => {
    customTheme = true;
    setTheme(document.documentElement.dataset.theme !== 'dark');
    try { localStorage.setItem(themeKey, document.documentElement.dataset.theme); }
    catch { /* The selection still applies to this page. */ }
  });

  function placeholder() {
    query.placeholder = query.clientWidth >= 310 ? 'Search names, descriptions and topics'
      : query.clientWidth >= 180 ? 'Search all projects' : 'Type here';
  }
  placeholder();
  window.addEventListener('resize', placeholder);

  // Fold accents on Latin letters only. Keep punctuation like C++, C# and
  // .NET literal, and preserve meaningful diacritics in other scripts.
  const fold = text => text.normalize('NFKD').toLowerCase()
    .replace(/(\p{Script=Latin})\p{M}+/gu, '$1').replace(/ß/g, 'ss')
    .replace(/ς/g, 'σ').normalize('NFC');
  const spaced = s => s.replace(/[\p{Pd}_ \t]+/gu, ' ').trim() || s;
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

  // Picker counts follow Hide forks, even before a search is entered.
  function facets(items) {
    const filters = { lang: new Map(), topic: new Map() };
    const labeled = { lang: 0, topic: 0 };
    function add(map, name) {
      if (!map.has(name)) map.set(name, { name, key: fold(name), size: 0 });
      map.get(name).size++;
    }
    for (const { r, topics } of items) {
      if (r.language) labeled.lang++;
      if (topics.length) labeled.topic++;
      add(filters.lang, languageOf(r));
      for (const topic of topics) add(filters.topic, topic);
    }
    const popular = (a, b) => b.size - a.size || compare(a.key, b.key);
    const languages = (a, b) => Number(a.name === 'Unspecified') - Number(b.name === 'Unspecified') || popular(a,b);
    return {
      total: items.length, labeled,
      lang: [...filters.lang.values()].sort(languages),
      topic: [...filters.topic.values()].sort(popular)
    };
  }

  const pickerScope = () => forks?.checked ? catalog.originals : catalog.all;

  function prepare(feed) {
    if (feed?.owner !== OWNER || feed.version !== 1 || !Number.isFinite(parseDate(feed.checked_at))
        || !Array.isArray(feed.repositories) || feed.repositories.length > 200000) {
      throw new Error('Invalid catalog');
    }
    const entries = [];
    let hasPush = false;
    const byName = new Map();
    for (const r of feed.repositories) {
      if (!isRepository(r)) continue;
      const key = r.name.toLowerCase();
      if (byName.has(key)) continue;
      const topics = [...new Set(r.topics)];
      const language = r.language || '';
      const tags = spaced(fold([language, ...topics].join('\n')));
      const name = spaced(key);
      // GitHub's updated_at can change without a push, especially for forks.
      const date = parseDate(r.pushed_at);
      if (Number.isFinite(date)) hasPush = true;
      const item = {
        r, key, topics, tags, name, date: Number.isFinite(date) ? date : -Infinity,
        index: name + '\n' + tags + '\n' + spaced(fold(r.description || ''))
      };
      entries.push(item);
      byName.set(key, item);
    }
    if (!entries.length && feed.repositories.length) throw new Error('No usable records');
    entries.sort((a,b) => b.r.stars - a.r.stars || compare(b.date, a.date) || compare(a.key, b.key));
    return {
      entries, byName, hasPush, checked: feed.checked_at, skipped: feed.repositories.length - entries.length,
      all: facets(entries), originals: facets(entries.filter(item => !item.r.fork))
    };
  }

  function withinFilters(item) {
    return (!forks?.checked || !item.r.fork) && (!selected.lang || languageOf(item.r) === selected.lang) &&
      (!selected.topic || item.topics.includes(selected.topic));
  }

  // One explicit suggestion, only after zero literal hits. Try adjacent swaps
  // first. The GitHub name cap bounds all candidates to fewer than 8,000 lookups.
  function* oneEdit(word) {
    const n = word.length;
    for (let i = 0; i + 1 < n; i++) {
      if (word[i] !== word[i + 1]) yield word.slice(0, i) + word[i + 1] + word[i] + word.slice(i + 2);
    }
    for (let i = 0; i < n; i++) yield word.slice(0, i) + word.slice(i + 1);
    if (n > 100) return;
    for (let i = 0; i <= n; i++) {
      const left = word.slice(0, i);
      const right = word.slice(i);
      for (const letter of 'abcdefghijklmnopqrstuvwxyz0123456789-_.') {
        if (i < n && letter !== word[i]) yield left + letter + right.slice(1);
        if (n < 100) yield left + letter + right;
      }
    }
  }

  function nearbyName() {
    const word = fold(query.value.trim());
    if (!/^[a-z0-9_.-]{3,101}$/.test(word) || catalog.byName.has(word)) return '';
    for (const candidate of oneEdit(word)) {
      const item = catalog.byName.get(candidate);
      if (item && withinFilters(item)) return item.r.name;
    }
    return '';
  }

  // Treat dashes and spaces alike. Punctuation in a language such as C++
  // remains literal. Unicode letters, digits and combining marks join a word.
  const tokens = s => [...new Set(spaced(s).split(/\s+/u).filter(Boolean))];
  function matcher(term) {
    const literal = term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const pattern = new RegExp('(?:^|[^\\p{L}\\p{N}\\p{M}])' + literal + '(?![\\p{L}\\p{N}\\p{M}])', 'u');
    return s => s.includes(term) && pattern.test(s);
  }
  const contains = (item, tests) => tests.every(matchesTerm => matchesTerm(item.index));

  function search() {
    const raw = fold(query.value.trim());
    const phrase = spaced(raw);
    const words = tokens(phrase).map(matcher);
    const matchesPhrase = matcher(phrase);
    const order = $('order').value;
    const rank = order === 'best' && words.length > 0;
    const found = [];
    let missingLanguage = 0;
    for (const item of catalog.entries) {
      if (!withinFilters(item)) continue;
      if (words.length && !contains(item, words)) continue;
      if (!item.r.language) missingLanguage++;
      if (rank) {
        const { key, name, tags } = item;
        // Prioritize exact names, then name prefixes. A bounded popularity
        // bonus lets a useful description compete with a secondary name token.
        const inName = matchesPhrase(name);
        let score = key === raw ? 10000 : name === phrase ? 8000 :
          inName && name.startsWith(phrase) ? 2000 : inName ? 300 :
          matchesPhrase(tags) ? 240 : matchesPhrase(item.index) ? 150 : 0;
        for (const matchesTerm of words) {
          if (matchesTerm(name)) score += 20;
          else if (matchesTerm(tags)) score += 12;
        }
        score += Math.min(350, Math.floor(60 * Math.log2(1 + item.r.stars)));
        item.score = score;
      }
      found.push(item);
    }
    if (rank) found.sort((a,b) => b.score - a.score);
    else if (order === 'recent') found.sort((a,b) => compare(b.date, a.date));
    else if (order === 'name') found.sort((a,b) => compare(a.key, b.key));
    const coverage = $('coverage');
    if (coverage) {
      coverage.hidden = !words.length || found.length < 2 || !missingLanguage || !!selected.lang;
      coverage.textContent = coverage.hidden ? '' : 'No language is listed for ' + count.format(missingLanguage)
        + ' of ' + count.format(found.length) + ' matches. Type a language in Search to include descriptions.';
    }
    return found;
  }

  // A missing label is never inferred from a description. Offer a separate
  // text search only when it has real matches and fits in the search box.
  function withoutFilters() {
    const raw = query.value.trim();
    const words = tokens(fold(raw));
    const labels = [selected.lang === 'Unspecified' ? '' : selected.lang, selected.topic];
    const extra = labels.filter(s => s && !tokens(fold(s)).every(t => words.includes(t)));
    const phrase = [raw, ...new Set(extra)].filter(Boolean).join(' ');
    const tests = words.map(matcher);
    const more = tokens(fold(phrase)).map(matcher);
    let total = 0;
    let missing = 0;
    let found = false;
    for (const item of catalog.entries) {
      if (!contains(item, tests)) continue;
      total++;
      if ((selected.lang && !item.r.language) || (selected.topic && !item.topics.length)) missing++;
      if (!found && extra.length && (!forks?.checked || !item.r.fork) && contains(item, more)) found = true;
    }
    return { total, missing, phrase: found && phrase.length <= query.maxLength ? phrase : '' };
  }

  function updateURL(push) {
    const url = new URL(location.href);
    url.search = '';
    url.hash = '';
    const params = url.searchParams;
    if (query.value.trim()) params.set('q', query.value.trim());
    if (selected.lang) params.set('lang', selected.lang);
    if (selected.topic) params.set('topic', selected.topic);
    if (forks?.checked) params.set('forks', 'hide');
    if ($('order').value !== 'best') params.set('sort', $('order').value);
    if (page > 1) params.set('page', String(page));
    if (url.href === location.href) return;
    history[push ? 'pushState' : 'replaceState'](null, '', url);
  }

  function restore() {
    editing = false;
    const p = new URLSearchParams(location.search);
    query.value = (p.get('q') || '').slice(0, query.maxLength);
    for (const type of Object.keys(selected)) {
      const value = p.get(type);
      selected[type] = label(value) ? value : '';
    }
    $('order').value = ['stars', 'recent', 'name'].includes(p.get('sort')) ? p.get('sort') : 'best';
    if (forks) forks.checked = p.get('forks') === 'hide';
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

  function project(item, directLink) {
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
    const time = get('time');
    const dateLabel = get('.updated .sr');
    if (Number.isFinite(date)) {
      dateLabel.textContent = 'Pushed ';
      time.textContent = shortDate.format(date);
      time.dateTime = r.pushed_at;
      time.title = 'Pushed ' + stamp.format(date) + ' UTC' + (r.fork ? ' · May include a sync from the parent project' : '');
    } else {
      dateLabel.textContent = 'Push date unavailable';
      time.replaceWith('—');
      get('.updated').title = 'No push date listed';
    }
    get('.license').textContent = r.license && r.license !== 'NOASSERTION' ? 'License · ' + r.license : 'License not specified';
    const link = get('a');
    link.href = 'https://github.com/standardgalactic/' + r.name;
    link.setAttribute('aria-label', 'View ' + r.name + ' on GitHub (opens in a new tab)');
    if (directLink) {
      // Make the destination directly accessible even with Details collapsed.
      const label = r.name.length <= 18 ? 'Open ' + r.name + ' on GitHub' : 'Open on GitHub';
      link.firstChild.nodeValue = label;
      const name = r.name.length <= 18 ? label : label + ' · ' + r.name;
      link.setAttribute('aria-label', name + ' (opens in a new tab)');
      el.classList.add('match');
      el.append(link);
    }
    const tags = get('.topics');
    for (const topic of topics) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = topic;
      button.dir = 'auto';
      button.setAttribute('aria-label', 'Filter by topic ' + topic);
      button.addEventListener('click', () => {
        selected.topic = topic;
        refresh(true, 'push');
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

  const suggestion = document.createElement('a');
  suggestion.id = 'suggestion';
  suggestion.className = 'primary';
  suggestion.hidden = true;
  $('recover').before(suggestion);
  suggestion.addEventListener('click', event => {
    if (event.button || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    const corrected = new URL(suggestion.href);
    if (!corrected.searchParams.has('lang')) selected.lang = '';
    if (!corrected.searchParams.has('topic')) selected.topic = '';
    query.value = corrected.searchParams.get('q');
    submitSearch();
  });

  function message(title, body, action, callback) {
    suggestion.hidden = true;
    suggestion.removeAttribute('href');
    suggestion.textContent = '';
    $('results').textContent = title;
    one('#message p').textContent = body;
    $('recover').textContent = action;
    $('recover').onclick = callback;
    $('message').hidden = false;
    $('table').hidden = true;
    $('pages').hidden = true;
  }

  function clearFilters() {
    if (forks) forks.checked = false;
    selected.lang = selected.topic = '';
    $('order').value = 'best';
    $('filterToggle')?.setAttribute('aria-expanded', 'false');
  }

  function reset() {
    submitWhenReady = false;
    query.value = '';
    clearFilters();
    refresh(true, 'push');
    query.focus();
  }

  function showFilters() {
    const toggle = $('filterToggle');
    const active = !!selected.lang || !!selected.topic || $('order').value !== 'best';
    $('reset').hidden = !active;
    // A cached copy of the previous page still has both filters, without a toggle.
    if (!toggle) return;
    toggle.hidden = !compactFilters.matches || active;
    $('filters').hidden = !toggle.hidden && toggle.getAttribute('aria-expanded') !== 'true';
    if ($('filters').hidden) closePicker(false);
  }
  compactFilters.addEventListener('change', showFilters);
  $('filterToggle')?.addEventListener('click', () => {
    $('filterToggle').setAttribute('aria-expanded', String($('filters').hidden));
    showFilters();
  });

  function showPage(push) {
    const total = matches.length;
    const last = Math.max(1, Math.ceil(total / PAGE));
    page = Math.min(Math.max(page, 1), last);
    $('share').hidden = true;
    clearTimeout(copyTimer);
    $('copy').lastChild.nodeValue = 'Copy link';
    updateURL(push);
    const searching = !!query.value.trim();
    const summary = count.format(total) + (searching ? (total === 1 ? ' match' : ' matches')
      : (total === 1 ? ' project' : ' projects'));
    $('results').textContent = summary;
    one('.sort').hidden = total < 2 && $('order').value === 'best';
    one('.tools').classList.toggle('single', one('.sort').hidden);
    const first = (page - 1) * PAGE;
    const list = document.createDocumentFragment();
    for (const item of matches.slice(first, first + PAGE)) {
      list.append(project(item, searching || !!selected.lang || !!selected.topic || forks?.checked));
    }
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
      const name = nearbyName();
      const filtered = selected.lang || selected.topic || forks?.checked;
      let hint = 'Try one keyword or check the spelling. Search looks at names, descriptions and labels.';
      let phrase = '';
      if (filtered && !name) {
        const broader = withoutFilters();
        phrase = broader.phrase;
        if (broader.total) {
          const summary = count.format(broader.total) + (broader.total === 1 ? ' project matches' : ' projects match');
          hint = summary + ' without filters.';
          if (forks?.checked && !selected.lang && !selected.topic) {
            hint = broader.total === 1 ? 'The only match is a fork.' : 'All ' + count.format(broader.total) + ' matches are forks.';
          }
          if (broader.missing) {
            const field = selected.lang && selected.topic ? 'a language or topic' : selected.lang ? 'a language' : 'a topic';
            const subject = broader.total === 1 ? 'It' : count.format(broader.missing);
            hint += ' ' + subject + (broader.missing === 1 ? ' lacks ' : ' lack ') + field + ' label.';
          }
          if (phrase) hint += ' Try a text search.';
        } else {
          hint = 'No matches even without filters. Try a complete project name or one word.';
        }
      }
      message('No matches', name ? '' : hint, filtered ? 'Remove filters' : 'Show all projects', filtered ? () => {
        selected.lang = selected.topic = '';
        if (forks) forks.checked = false;
        submitSearch();
      } : reset);
      if (name || phrase) {
        const corrected = new URL(location.href);
        if (phrase) {
          corrected.searchParams.delete('lang');
          corrected.searchParams.delete('topic');
        }
        corrected.searchParams.set('q', name || phrase);
        suggestion.href = corrected.href;
        suggestion.textContent = name ? 'Did you mean ' + name + '?' : 'Search “' + phrase + '”';
        suggestion.hidden = false;
      }
    }
    clearTimeout(alertTimer);
    alertTimer = setTimeout(() => {
      const firstName = searching && total ? '. First match is ' + matches[first].r.name : '';
      $('announcer').textContent = total ? summary + (last > 1 ? ', page ' + page + ' of ' + last : '') + firstName
        : [$('results').textContent, one('#message p').textContent, suggestion.textContent].filter(Boolean).join(' ');
    }, 180);
  }

  function refresh(firstPage, navigation = 'replace') {
    cancelAnimationFrame(pending);
    closePicker(false);
    // Keep the previous search for Back. Coalesce typing into one step and
    // end that step on a deliberate action, including submitting unchanged text.
    const priorURL = location.href;
    const push = navigation === 'push' || (navigation === 'edit' && !editing);
    if (firstPage) page = 1;
    $('clear').hidden = !query.value;
    one('kbd').hidden = !!query.value;
    showFilters();
    for (const type of Object.keys(selected)) {
      const value = selected[type];
      const button = $(type);
      button.querySelector('span').textContent = value || LABELS[type];
      button.classList.toggle('selected', !!value);
      button.setAttribute('aria-label', LABELS[type] + (value ? ', ' + value : ', all'));
      button.title = value || LABELS[type];
    }
    if (catalog) {
      matches = search();
      showPage(push);
    } else if (firstPage) {
      updateURL(push);
    }
    // A trailing space can leave the URL unchanged. Wait for the first actual
    // query change before replacing subsequent edits in the same entry.
    if (navigation === 'edit') editing ||= location.href !== priorURL;
    else if (navigation === 'push') editing = false;
  }

  function go(target) {
    editing = false;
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
    refresh(true, 'push');
    if ($('filters')?.hidden) $('filterToggle')?.focus();
  }

  function pickList() {
    const term = fold($('pickQuery').value.trim());
    const scope = pickerScope();
    const options = scope[picker];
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
    if (!term) option(picker === 'lang' ? 'All languages' : 'All topics', scope.total, '');
    for (const entry of part) option(entry.name, entry.size, entry.name);
    $('choices').replaceChildren(list);
    $('choices').scrollTop = 0;
    const paged = hits.length > CHOICES;
    $('pickPrev').hidden = $('pickNext').hidden = !paged;
    $('pickPrev').disabled = pickPage === 0;
    $('pickNext').disabled = first + part.length >= hits.length;
    $('pickHint').textContent = !hits.length ? 'No matching labels. Try typing the word in the main search box.' : paged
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
    const note = $('pickNote');
    if (note) {
      const kind = type === 'lang' ? 'a language' : 'a topic';
      const scope = pickerScope();
      note.textContent = count.format(scope.labeled[type]) + ' of ' + count.format(scope.total)
        + ' projects list ' + kind + '. Try the main search box to include descriptions.';
    }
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
    } else if (e.key === '/' && !e.target.matches('input:not([type=checkbox]),select,textarea') && !query.disabled) {
      e.preventDefault();
      closePicker(false);
      query.focus();
    }
  });
  function requestSearch(e) {
    submitWhenReady = false;
    if (e.isComposing) return;
    cancelAnimationFrame(pending);
    pending = requestAnimationFrame(() => refresh(true, 'edit'));
  }
  one('.search-field').addEventListener('click', () => query.focus());
  query.addEventListener('input', requestSearch);
  query.addEventListener('compositionend', requestSearch);
  function submitSearch() {
    refresh(true, 'push');
    if (!catalog) {
      submitWhenReady = true;
      query.blur();
      if ($('listing').getAttribute('aria-busy') === 'false') load();
      $('results').textContent = 'Loading projects to search…';
      return;
    }
    $('results').focus({preventScroll:true});
    const outcome = one('#rows .match > a') || one('#rows summary') || (suggestion.hidden ? $('recover') : suggestion);
    const view = window.visualViewport;
    if ($('results').getBoundingClientRect().top < 0) {
      $('listing').scrollIntoView({block:'start'});
    } else if (outcome.getBoundingClientRect().bottom > (view?.height || innerHeight) - 12) {
      outcome.scrollIntoView({block:'nearest'});
    }
  }
  $('finder').addEventListener('submit', e => {
    e.preventDefault();
    if (!picker) submitSearch();
  });
  $('example')?.addEventListener('click', () => {
    clearFilters();
    query.value = 'ABIRL';
    submitSearch();
  });
  $('clear').addEventListener('click', () => {
    submitWhenReady = false;
    query.value = '';
    refresh(true, 'push');
    query.focus();
  });
  $('reset').addEventListener('click', reset);
  forks?.addEventListener('change', () => refresh(true, 'push'));
  $('order').addEventListener('change', () => refresh(true, 'push'));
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
  window.addEventListener('popstate', () => { submitWhenReady = false; restore(); });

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
    for (const id of ['lang','topic']) $(id).disabled = true;
    for (const id of ['notice','share']) $(id).hidden = true;
    if (forks) forks.parentElement.hidden = true;
    one('.checked').hidden = one('.actions').hidden = true;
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
      if (forks) forks.parentElement.hidden = false;
      $('table').classList.toggle('no-push-times', !catalog.hasPush);
      recent.disabled = !catalog.hasPush;
      recent.textContent = catalog.hasPush ? 'Last push' : 'No push dates';
      const checked = Date.parse(catalog.checked);
      $('checked').dateTime = catalog.checked;
      $('checked').textContent = stamp.format(checked) + ' UTC';
      one('.checked').hidden = false;
      for (const id of ['lang','topic']) $(id).disabled = false;
      one('.actions').hidden = false;
      notice();
      if (submitWhenReady) {
        submitWhenReady = false;
        submitSearch();
      } else refresh(false);
    } catch {
      submitWhenReady = false;
      message(navigator.onLine ? 'Couldn’t load the catalog' : 'You’re offline',
        navigator.onLine ? 'Check your connection and try again. The catalog may be temporarily unavailable.' :
          'Connect to the internet, then try loading the catalog again.', 'Try again', load);
      $('announcer').textContent = $('results').textContent;
    } finally {
      clearTimeout(timeout);
      $('listing').setAttribute('aria-busy', 'false');
    }
  }

  query.disabled = false;
  restore();
  load();
})();
