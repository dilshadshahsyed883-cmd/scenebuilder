(() => {
  const root = document.getElementById('ce-import');
  const csrf = root.dataset.csrf;
  const msg = document.getElementById('ce-message');
  const batchMsg = document.getElementById('ce-batch-message');
  const jsonBox = document.getElementById('ce-json');
  const labelBox = document.getElementById('ce-label');
  const jobsBox = document.getElementById('ce-jobs');
  const autoBox = document.getElementById('ce-auto-result');
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  const say = (text, error=false) => { msg.textContent = text; msg.classList.toggle('error', error); };
  const sayBatch = (text, error=false) => { batchMsg.textContent = text; batchMsg.classList.toggle('error', error); };
  async function busy(button, work) {
    if (!button) return work();
    const label = button.textContent;
    button.disabled = true; button.setAttribute('aria-busy', 'true');
    button.textContent = 'Working…';
    try { return await work(); }
    finally {
      button.disabled = false; button.removeAttribute('aria-busy');
      button.textContent = label;
    }
  }
  // ---- Batch Work / Link Work sub-tabs (Studio tab style) ----
  const ceTabs = [...document.querySelectorAll('[data-ce-tab]')];
  function showCeTab(name) {
    ceTabs.forEach(t => {
      const on = t.dataset.ceTab === name;
      t.classList.toggle('active', on);
      t.setAttribute('aria-selected', on ? 'true' : 'false');
    });
    document.querySelectorAll('[data-ce-panel]').forEach(panel => {
      panel.hidden = panel.dataset.cePanel !== name;
    });
    try { localStorage.setItem('ce-tab', name); } catch (e) {}
  }
  ceTabs.forEach(t => t.addEventListener('click', () => showCeTab(t.dataset.ceTab)));
  let savedTab = 'batch';
  try { savedTab = localStorage.getItem('ce-tab') || 'batch'; } catch (e) {}
  showCeTab(['link','transcript'].includes(savedTab) ? savedTab : 'batch');

  let autoJobId = '';
  let autoSignature = '';
  let lastJobs = [];

  async function api(path, body) {
    const res = await fetch(path, body ? {
      method: 'POST', headers: {'Content-Type': 'application/json', 'X-Clip-CSRF': csrf},
      body: JSON.stringify(body)} : {});
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || ('Request failed ' + res.status));
    return data;
  }

  // ---- Import JSON ----
  const drop = document.getElementById('ce-drop');
  const file = document.getElementById('ce-file');
  async function loadFile(f) {
    if (!f) return;
    if (f.size > 2 * 1024 * 1024) return say('JSON larger than 2 MB', true);
    jsonBox.value = await f.text();
    if (!labelBox.value) labelBox.value = f.name.replace(/\.json$/i, '');
    preview();
  }
  drop.addEventListener('click', () => file.click());
  drop.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') file.click(); });
  file.addEventListener('change', () => loadFile(file.files[0]));
  ['dragover','dragenter'].forEach(ev => drop.addEventListener(ev, e => { e.preventDefault(); drop.classList.add('drag'); }));
  ['dragleave','drop'].forEach(ev => drop.addEventListener(ev, e => { e.preventDefault(); drop.classList.remove('drag'); }));
  drop.addEventListener('drop', e => loadFile(e.dataTransfer.files[0]));

  async function preview() {
    try {
      const d = await api('/api/clip-extractor/preview', {json_text: jsonBox.value});
      say(`${d.kind === 'supporting' ? 'Supporting' : 'B-Roll'} JSON OK: ${d.count} clips (${d.names.join(', ')}${d.count > 10 ? ', …' : ''}). Ready to queue.`);
      return true;
    } catch (e) { say(e.message, true); return false; }
  }
  document.getElementById('ce-preview').addEventListener('click', e => busy(e.currentTarget, preview));
  document.getElementById('ce-start').addEventListener('click', e => busy(e.currentTarget, async () => {
    try {
      const d = await api('/api/clip-extractor/jobs', {json_text: jsonBox.value, label: labelBox.value});
      say(`Queued "${d.job.label}" — ${d.job.total} clips. Cached clips will skip automatically.`);
      refresh();
    } catch (e) { say(e.message, true); }
  }));

  // ---- YouTube Batch ----
  const batchText = document.getElementById('ce-batch-text');
  const fields = {
    total: document.getElementById('ce-total'),
    min_seconds: document.getElementById('ce-min'),
    max_seconds: document.getElementById('ce-max'),
    cut: document.getElementById('ce-cut'),
    audio: document.getElementById('ce-audio'),
    clips: document.getElementById('ce-clips'),
  };
  function batchPayload() {
    return {text: batchText.value, settings: {
      total: Number(fields.total.value), min_seconds: Number(fields.min_seconds.value),
      max_seconds: Number(fields.max_seconds.value), cut: fields.cut.value,
      audio: fields.audio.checked, clips: Number(fields.clips.value)}};
  }
  function signature() { return JSON.stringify(batchPayload()); }
  function invalidateAuto() {
    if (autoJobId && signature() !== autoSignature) {
      autoJobId = ''; autoBox.hidden = true;
      sayBatch('Settings ya links badal gaye — Auto Select dobara chalao, ya Add to Queue seedha naya Auto Select + extraction karega.');
    }
  }
  [batchText, ...Object.values(fields)].forEach(el =>
    el.addEventListener('input', invalidateAuto));
  document.getElementById('ce-batch-clear').addEventListener('click', () => {
    batchText.value = ''; autoJobId = ''; autoBox.hidden = true;
    sayBatch(''); batchText.focus();
  });
  document.getElementById('ce-auto-select').addEventListener('click', e => busy(e.currentTarget, async () => {
    try {
      const d = await api('/api/clip-extractor/batch/auto-select', batchPayload());
      autoJobId = d.job.id; autoSignature = signature();
      sayBatch(`Auto Select chal raha hai — ${d.job.sources} sources analyze ho rahe hain. Queue mein progress dekho.` +
        (d.warnings.length ? ' ' + d.warnings.join(' ') : ''));
      refresh();
    } catch (e) { sayBatch(e.message, true); }
  }));
  document.getElementById('ce-batch-start').addEventListener('click', e => busy(e.currentTarget, async () => {
    try {
      const payload = batchPayload();
      if (autoJobId && signature() === autoSignature) payload.auto_job_id = autoJobId;
      const d = await api('/api/clip-extractor/batch/start', payload);
      sayBatch(payload.auto_job_id
        ? `Queued "${d.job.label}" — tayyar Auto Select selection extract ho rahi hai.`
        : `Queued "${d.job.label}" — pehle Auto Select, phir extraction, aik hi job mein.`);
      refresh();
    } catch (e) { sayBatch(e.message, true); }
  }));

  function renderAutoResult(job) {
    if (!job || !job.has_json) { if (!autoJobId) autoBox.hidden = true; return; }
    const sel = job.selection || {};
    const by = sel.by_category || {};
    const labels = {face:'Closeup', action:'Action', bench:'Sideline', crowd:'Crowd', stadium:'Stadium'};
    const chips = Object.keys(labels).map(k =>
      `<span class="ce-chip">${labels[k]} ${by[k] || 0}</span>`).join('');
    autoBox.hidden = false;
    autoBox.innerHTML = `<h3>Auto Select tayyar: ${sel.selected ?? job.total}/${sel.requested ?? ''} clips · ${sel.sources ?? job.sources} sources</h3>
      <div class="ce-meta">Score floor se neeche wala clip shamil nahi. Add to Queue &amp; Start yehi selection extract karega.</div>
      <div class="ce-chips">${chips}</div>
      <div class="ce-job-actions">
        <a class="ce-btn small" href="/api/clip-extractor/jobs/${job.id}/json">Download selected JSON</a>
        ${job.has_contact ? `<a class="ce-btn small" href="/api/clip-extractor/jobs/${job.id}/contact-sheet">Contact sheet</a>` : ''}
      </div>
      ${job.has_contact ? `<img loading="lazy" src="/api/clip-extractor/jobs/${job.id}/contact-sheet" alt="Auto Select contact sheet">` : ''}`;
  }

  // ---- Queue ----
  document.getElementById('ce-remove-completed').addEventListener('click', async () => {
    try { await api('/api/clip-extractor/jobs/none/action', {action: 'remove_completed'}); refresh(); }
    catch (e) { say(e.message, true); }
  });
  async function act(jobId, action, clipIds) {
    try { await api(`/api/clip-extractor/jobs/${jobId}/action`, {action, clip_ids: clipIds || []}); refresh(); }
    catch (e) { say(e.message, true); }
  }
  window.ceAct = act;
  window.ceRetrySelected = jobId => {
    const ids = [...document.querySelectorAll(`input[data-job="${jobId}"]:checked`)].map(x => x.value);
    act(jobId, 'retry', ids);
  };
  window.ceDeleteSelected = jobId => {
    const ids = [...document.querySelectorAll(`input[data-job="${jobId}"]:checked`)].map(x => x.value);
    if (ids.length) act(jobId, 'delete_clips', ids); else say('Select clips first', true);
  };

  function resultLine(job) {
    if (job.error) return `<div class="ce-result error">${esc(job.error)}</div>`;
    if (job.state === 'running' || job.state === 'queued')
      return `<div class="ce-result">${esc(job.stage)} · ${job.progress}%</div>`;
    if (job.auto_only && job.has_json)
      return `<div class="ce-result">Selected ${job.total} clips · JSON + contact sheet tayyar</div>`;
    const bits = [`${job.done}/${job.total} clips`];
    if (job.failed) bits.push(`${job.failed} failed`);
    if (job.failures && job.failures.length) bits.push(`${job.failures.length} source fail`);
    return `<div class="ce-result">${esc(bits.join(' · '))}</div>`;
  }

  function jobHtml(job) {
    const rows = job.clips.map(c => `<tr>
      <td><input type="checkbox" data-job="${job.id}" value="${c.id}" aria-label="Select ${esc(c.name)}"></td>
      <td><strong>${esc(c.name)}</strong>${c.cached ? ' <span class="ce-meta">(cached)</span>' : ''}${c.error ? `<div class="ce-err">${esc(c.error)}</div>` : ''}</td>
      <td class="ce-meta">${esc(c.category || c.mode)}${c.score != null ? ` · score ${Math.round(c.score)}` : ''} · ${c.start}s–${c.end}s<br><a href="${esc(c.url)}" target="_blank" rel="noopener">source</a></td>
      <td class="ce-state ${c.state}">${c.state}</td><td>${c.progress}%</td></tr>`).join('');
    const active = ['queued','running','paused'].includes(job.state);
    const kindLabel = job.source_type === 'batch'
      ? `YouTube Batch · ${job.sources} sources · ${job.settings.cut || 'smart'} · audio ${job.settings.audio ? 'on' : 'off'}`
      : (job.kind === 'supporting' ? 'Supporting · Accurate' : 'B-Roll · Smart');
    return `<article class="ce-job">
      <div class="ce-job-head">
        <div><h3>${esc(job.label)}</h3>
        <div class="ce-meta">${esc(kindLabel)} · stage: ${esc(job.stage)}</div></div>
        <span class="ce-status ${job.state}">${job.state}</span>
      </div>
      <div class="ce-bar" role="progressbar" aria-valuenow="${job.progress}" aria-valuemin="0" aria-valuemax="100"><i style="width:${job.progress}%"></i></div>
      ${resultLine(job)}
      ${job.clips.length ? `<details ${active ? 'open' : ''}><summary>${job.total} clips</summary>
      <div class="ce-table-wrap"><table class="ce-table"><thead><tr><th></th><th>Clip</th><th>Source</th><th>Status</th><th>%</th></tr></thead><tbody>${rows}</tbody></table></div></details>` : ''}
      <div class="ce-job-actions">
        ${job.state === 'paused'
          ? `<button class="ce-btn small" onclick="ceAct('${job.id}','resume')">Resume pending</button>`
          : active ? `<button class="ce-btn small" onclick="ceAct('${job.id}','pause')">Pause after batch</button>` : ''}
        ${active ? `<button class="ce-btn small danger" onclick="ceAct('${job.id}','cancel')">Cancel Selected</button>` : ''}
        <button class="ce-btn small" onclick="ceRetrySelected('${job.id}')">Retry Selected</button>
        <button class="ce-btn small" onclick="ceDeleteSelected('${job.id}')">Delete Selected</button>
        ${job.done || job.has_json ? `<a class="ce-btn small primary" href="/api/clip-extractor/jobs/${job.id}/zip">Download ZIP${job.done ? ` (${job.done})` : ''}</a>` : ''}
        ${job.has_json ? `<a class="ce-btn small" href="/api/clip-extractor/jobs/${job.id}/json">Selected JSON</a>` : ''}
        ${(job.failed || job.total > job.done + job.failed) ? `<a class="ce-btn small" href="/api/clip-extractor/jobs/${job.id}/failed-json">Export Failed JSON</a>` : ''}
        ${job.has_contact ? `<a class="ce-btn small" href="/api/clip-extractor/jobs/${job.id}/contact-sheet">Contact sheet</a>` : ''}
        <button class="ce-btn small danger" onclick="if(confirm('Delete this job? Cached clips stay for re-import.'))ceAct('${job.id}','delete_job')">Delete Job</button>
      </div></article>`;
  }

  let timer = null;
  async function refresh() {
    try {
      const d = await api('/api/clip-extractor/jobs');
      lastJobs = d.jobs;
      const activeCount = d.jobs.filter(j => ['queued','running'].includes(j.state)).length;
      document.getElementById('ce-queue-summary').textContent = d.jobs.length
        ? `${d.jobs.length} batch${d.jobs.length > 1 ? 'es' : ''} · ${activeCount} active · status, progress aur result har batch ke saath.`
        : 'Jobs yahan batch ki surat mein dikhte hain — status, progress aur result ke saath.';
      jobsBox.innerHTML = d.jobs.length ? d.jobs.map(jobHtml).join('')
        : '<div class="ce-empty">No jobs yet. Import a JSON ya YouTube Batch chalao — queue yahan nazar aayegi.</div>';
      const autoJob = d.jobs.find(j => j.id === autoJobId);
      if (autoJob) {
        renderAutoResult(autoJob);
        if (autoJob.state === 'done' && autoJob.has_json)
          sayBatch(`Auto Select tayyar: ${autoJob.selection.selected}/${autoJob.selection.requested} clips. Ab Add to Queue & Start dabao.`);
        else if (autoJob.state === 'partial')
          sayBatch(autoJob.error || 'Auto Select partial — queue mein wajah dekho.', true);
      }
      const health = d.health || {};
      const parallelSel = document.getElementById('ce-parallel');
      if (parallelSel && health.parallel
          && document.activeElement !== parallelSel)
        parallelSel.value = String(health.parallel);
      const healthPill = document.getElementById('ce-health');
      if (healthPill && health.parallel)
        healthPill.textContent = `Worker ready \u00b7 1080p \u00b7 parallel ${health.parallel} \u00b7 gap 5-10s`;
      const pill = document.getElementById('ce-proxy-pill');
      if (pill) {
        pill.textContent = health.proxy ? 'Proxy on' : 'Proxy not configured';
        pill.className = 'ce-pill ' + (health.proxy ? 'ok' : 'warn');
      }
      clearTimeout(timer);
      if (activeCount) timer = setTimeout(refresh, 3000);
    } catch (e) { jobsBox.innerHTML = `<div class="ce-empty">${esc(e.message)}</div>`; }
  }
  const parallelSel = document.getElementById('ce-parallel');
  if (parallelSel) parallelSel.addEventListener('change', async () => {
    try {
      const d = await api('/api/clip-extractor/settings',
                          {parallel: Number(parallelSel.value)});
      say(`Parallel workers ${d.parallel} set \u2014 chalti job par live apply ho gaya.`);
      refresh();
    } catch (e) { say(e.message, true); refresh(); }
  });
  refresh();
})();

// Proxy Settings popup: admin edits, saved value never shown back.
(() => {
  const dialog = document.getElementById('ce-proxy-dialog');
  if (!dialog) return;
  const csrf = document.getElementById('ce-import').dataset.csrf;
  const status = document.getElementById('ce-proxy-status');
  const note = document.getElementById('ce-proxy-message');
  const enabled = document.getElementById('ce-proxy-enabled');
  const url = document.getElementById('ce-proxy-url');
  const buttons = ['ce-proxy-test','ce-proxy-clear','ce-proxy-save']
    .map(id => document.getElementById(id));
  async function call(path, body) {
    const res = await fetch(path, body ? {method:'POST',
      headers:{'Content-Type':'application/json','X-Clip-CSRF':csrf},
      body:JSON.stringify(body)} : {});
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || ('Request failed ' + res.status));
    return data;
  }
  function show(d) {
    enabled.checked = !!d.enabled;
    status.textContent = d.configured
      ? `Proxy ON · ${d.count || 1} ${(d.count || 1) > 1 ? 'proxies rotate' : 'proxy'} · ${(d.hosts && d.hosts.length ? d.hosts : [d.masked]).join(', ')} · source: ${d.source}`
      : 'Proxy OFF / not configured — VPS downloads need a proxy.';
    const locked = !d.is_admin;
    [enabled, url, ...buttons].forEach(el => { el.disabled = locked; });
    if (locked) note.textContent = 'Only an admin can change proxy settings.';
  }
  document.getElementById('ce-proxy-open').addEventListener('click', async () => {
    url.value = ''; note.textContent = '';
    dialog.showModal();
    try { show(await call('/api/clip-extractor/proxy')); }
    catch (e) { status.textContent = e.message; }
  });
  document.getElementById('ce-proxy-close').addEventListener('click', () => dialog.close());
  document.getElementById('ce-proxy-save').addEventListener('click', async () => {
    try {
      show(await call('/api/clip-extractor/proxy',
        {enabled: enabled.checked, url: url.value.trim()}));
      url.value = '';
      note.textContent = 'Saved. New downloads will use this setting.';
    } catch (e) { note.textContent = e.message; }
  });
  document.getElementById('ce-proxy-test').addEventListener('click', async () => {
    note.textContent = 'Testing…';
    try {
      const d = await call('/api/clip-extractor/proxy/test', {urls: url.value.trim()});
      note.textContent = (d.results && d.results.length)
        ? d.results.map(r => r.ok
            ? `${r.masked} OK · exit IP ${r.exit_ip}`
            : `${r.masked} FAIL`).join(' · ')
        : 'Proxy OK · exit IP ' + d.exit_ip;
    } catch (e) { note.textContent = e.message; }
  });
  document.getElementById('ce-proxy-clear').addEventListener('click', async () => {
    try {
      show(await call('/api/clip-extractor/proxy/clear', {}));
      url.value = '';
      note.textContent = 'Cleared. Environment proxy (if any) applies again.';
    } catch (e) { note.textContent = e.message; }
  });
})();

// Muse Access popup: token shown once, server stores hash only.
(() => {
  const dialog = document.getElementById('ce-token-dialog');
  if (!dialog) return;
  const csrf = document.getElementById('ce-import').dataset.csrf;
  const status = document.getElementById('ce-token-status');
  const note = document.getElementById('ce-token-message');
  const value = document.getElementById('ce-token-value');
  async function call(path, body) {
    const res = await fetch(path, body ? {method:'POST',
      headers:{'Content-Type':'application/json','X-Clip-CSRF':csrf},
      body:JSON.stringify(body)} : {});
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || ('Request failed ' + res.status));
    return data;
  }
  function show(d) {
    status.textContent = d.configured
      ? 'Token ON · bana tha ' + String(d.created || '').slice(0, 10) + ' · full token dobara nahi milega'
      : 'Token nahi hai — Generate dabao.';
  }
  document.getElementById('ce-token-open').addEventListener('click', async () => {
    value.value = ''; note.textContent = '';
    dialog.showModal();
    try { show(await call('/api/clip-extractor/api-token')); }
    catch (e) { status.textContent = e.message; }
  });
  document.getElementById('ce-token-close').addEventListener('click', () => { value.value = ''; dialog.close(); });
  document.getElementById('ce-token-generate').addEventListener('click', async () => {
    try {
      const d = await call('/api/clip-extractor/api-token/generate', {});
      value.value = d.token; show(d);
      note.textContent = 'Token copy karke secure vault mein rakho. Purana token ab band hai.';
    } catch (e) { note.textContent = e.message; }
  });
  document.getElementById('ce-token-copy').addEventListener('click', async () => {
    if (!value.value) { note.textContent = 'Pehle Generate dabao.'; return; }
    try { await navigator.clipboard.writeText(value.value); note.textContent = 'Copied.'; }
    catch (e) { value.select(); note.textContent = 'Select kar diya, Ctrl+C dabao.'; }
  });
  document.getElementById('ce-token-revoke').addEventListener('click', async () => {
    try {
      show(await call('/api/clip-extractor/api-token/revoke', {}));
      value.value = ''; note.textContent = 'Token revoke ho gaya. API access band hai.';
    } catch (e) { note.textContent = e.message; }
  });
  // ---- Transcript Pull ----
  const trText = document.getElementById('ce-transcript-text');
  const trMsg = document.getElementById('ce-transcript-message');
  const trBox = document.getElementById('ce-transcript-result');
  const trZip = document.getElementById('ce-transcript-zip');
  const sayTr = (text, error=false) => { trMsg.textContent = text; trMsg.classList.toggle('error', error); };
  async function pollTranscript(id) {
    const d = await api('/api/clip-extractor/transcripts/' + id);
    const j = d.job;
    sayTr(`Transcript job ${j.state}: ${j.done}/${j.total} done` +
          (j.failed ? `, ${j.failed} failed` : '') + '.');
    trBox.hidden = false;
    trBox.innerHTML = j.items.map(i =>
      `<div class="ce-meta">${esc(i.video_id)} · ${esc(i.status)}` +
      (i.title ? ' · ' + esc(i.title) : '') +
      (i.cached ? ' · cached' : '') +
      (i.error ? ' · ' + esc(i.error) : '') + '</div>').join('');
    if (['done','partial','failed'].includes(j.state)) {
      if (j.done) { trZip.href = '/api/clip-extractor/transcripts/' + id + '/zip'; trZip.hidden = false; }
      return;
    }
    setTimeout(() => pollTranscript(id).catch(e => sayTr(e.message, true)), 2000);
  }
  document.getElementById('ce-transcript-start').addEventListener('click', e => busy(e.currentTarget, async () => {
    try {
      trZip.hidden = true;
      const urls = trText.value.split(/\n+/).map(x => x.trim()).filter(Boolean);
      const d = await api('/api/clip-extractor/transcripts', {urls});
      sayTr(`Queued ${d.job.total} transcripts — proxy rotation se pull ho rahe hain.`);
      pollTranscript(d.job.id);
    } catch (err) { sayTr(err.message, true); }
  }));

})();

// Webhook popup: admin edits, saved URL/secret never shown back.
(() => {
  const dialog = document.getElementById('ce-webhook-dialog');
  if (!dialog) return;
  const csrf = document.getElementById('ce-import').dataset.csrf;
  const status = document.getElementById('ce-webhook-status');
  const note = document.getElementById('ce-webhook-message');
  const enabled = document.getElementById('ce-webhook-enabled');
  const url = document.getElementById('ce-webhook-url');
  const secret = document.getElementById('ce-webhook-secret');
  const buttons = ['ce-webhook-test','ce-webhook-clear','ce-webhook-save']
    .map(id => document.getElementById(id));
  async function call(path, body) {
    const res = await fetch(path, body ? {method:'POST',
      headers:{'Content-Type':'application/json','X-Clip-CSRF':csrf},
      body:JSON.stringify(body)} : {});
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || ('Request failed ' + res.status));
    return data;
  }
  function show(d) {
    enabled.checked = d.configured ? !!d.enabled : true;
    const last = d.last_delivery
      ? ` · last: ${d.last_delivery.event} ${d.last_delivery.ok ? 'OK' : 'fail'} (${d.last_delivery.status ?? 'no reply'})`
      : '';
    status.textContent = d.configured
      ? `Webhook ${d.enabled ? 'ON' : 'OFF'} · host: ${d.host}${last}`
      : 'Webhook nahi hai — URL lagao, Save karo, phir Test Ping.';
    [enabled, url, ...buttons].forEach(el => { el.disabled = !d.is_admin; });
    if (!d.is_admin) note.textContent = 'Only an admin can change webhook settings.';
  }
  document.getElementById('ce-webhook-open').addEventListener('click', async () => {
    url.value = ''; secret.value = ''; note.textContent = '';
    dialog.showModal();
    try { show(await call('/api/clip-extractor/webhook')); }
    catch (e) { status.textContent = e.message; }
  });
  document.getElementById('ce-webhook-close').addEventListener('click',
    () => { url.value = ''; secret.value = ''; dialog.close(); });
  document.getElementById('ce-webhook-save').addEventListener('click', async () => {
    try {
      const d = await call('/api/clip-extractor/webhook',
        {enabled: enabled.checked, urls: url.value.trim()});
      show(d); url.value = '';
      if (d.secret) {
        secret.value = d.secret;
        note.textContent = 'Saved. Signing secret copy kar lo, dobara nahi milega. Ab Test Ping dabao.';
      } else note.textContent = 'Saved.';
    } catch (e) { note.textContent = e.message; }
  });
  document.getElementById('ce-webhook-test').addEventListener('click', async () => {
    note.textContent = 'Testing… (pehle Save lazmi hai)';
    try {
      const d = await call('/api/clip-extractor/webhook/test', {});
      note.textContent = `Test Ping OK · ${d.host} ne ${d.status} diya.`;
      show(await call('/api/clip-extractor/webhook'));
    } catch (e) { note.textContent = e.message; }
  });
  document.getElementById('ce-webhook-clear').addEventListener('click', async () => {
    try {
      show(await call('/api/clip-extractor/webhook/clear', {}));
      url.value = ''; secret.value = '';
      note.textContent = 'Cleared. Dobara Save par naya secret banega.';
    } catch (e) { note.textContent = e.message; }
  });
})();
