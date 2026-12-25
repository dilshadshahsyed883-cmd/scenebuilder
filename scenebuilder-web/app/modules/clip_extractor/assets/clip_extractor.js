(() => {
  const root = document.getElementById('ce-import');
  const csrf = root.dataset.csrf;
  const msg = document.getElementById('ce-message');
  const jsonBox = document.getElementById('ce-json');
  const labelBox = document.getElementById('ce-label');
  const jobsBox = document.getElementById('ce-jobs');
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  const say = (text, error=false) => { msg.textContent = text; msg.classList.toggle('error', error); };

  async function api(path, body) {
    const res = await fetch(path, body ? {
      method: 'POST', headers: {'Content-Type': 'application/json', 'X-Clip-CSRF': csrf},
      body: JSON.stringify(body)} : {});
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || ('Request failed ' + res.status));
    return data;
  }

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
  document.getElementById('ce-preview').addEventListener('click', preview);
  document.getElementById('ce-start').addEventListener('click', async () => {
    try {
      const d = await api('/api/clip-extractor/jobs', {json_text: jsonBox.value, label: labelBox.value});
      say(`Queued "${d.job.label}" — ${d.job.total} clips. Cached clips will skip automatically.`);
      refresh();
    } catch (e) { say(e.message, true); }
  });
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

  function jobHtml(job) {
    const rows = job.clips.map(c => `<tr>
      <td><input type="checkbox" data-job="${job.id}" value="${c.id}"></td>
      <td><strong>${esc(c.name)}</strong>${c.cached ? ' <span class="ce-meta">(cached)</span>' : ''}${c.error ? `<div class="ce-err">${esc(c.error)}</div>` : ''}</td>
      <td class="ce-meta">${esc(c.mode)} · ${c.start}s–${c.end}s<br><a href="${esc(c.url)}" target="_blank" rel="noopener">source</a></td>
      <td class="ce-state ${c.state}">${c.state}</td><td>${c.progress}%</td></tr>`).join('');
    const active = ['queued','running','paused'].includes(job.state);
    return `<div class="ce-job">
      <div class="ce-row"><h3>${esc(job.label)}</h3>
      <span class="ce-meta">${job.kind === 'supporting' ? 'Supporting · Accurate' : 'B-Roll · Smart'} · ${job.done}/${job.total} done${job.failed ? ` · ${job.failed} failed` : ''} · ${job.state}</span></div>
      <div class="ce-bar"><i style="width:${job.progress}%"></i></div>
      <table class="ce-table"><thead><tr><th></th><th>Clip</th><th>Source</th><th>Status</th><th>%</th></tr></thead><tbody>${rows}</tbody></table>
      <div class="ce-job-actions">
        ${job.state === 'paused'
          ? `<button class="ce-btn small" onclick="ceAct('${job.id}','resume')">Resume</button>`
          : active ? `<button class="ce-btn small" onclick="ceAct('${job.id}','pause')">Pause</button>` : ''}
        ${active ? `<button class="ce-btn small danger" onclick="ceAct('${job.id}','cancel')">Cancel</button>` : ''}
        <button class="ce-btn small" onclick="ceRetrySelected('${job.id}')">Retry Selected</button>
        <button class="ce-btn small" onclick="ceDeleteSelected('${job.id}')">Delete Selected</button>
        ${job.done ? `<a class="ce-btn small primary" href="/api/clip-extractor/jobs/${job.id}/zip">Download ZIP (${job.done})</a>` : ''}
        <button class="ce-btn small danger" onclick="if(confirm('Delete this job? Cached clips stay for re-import.'))ceAct('${job.id}','delete_job')">Delete Job</button>
      </div></div>`;
  }

  let timer = null;
  async function refresh() {
    try {
      const d = await api('/api/clip-extractor/jobs');
      jobsBox.innerHTML = d.jobs.length ? d.jobs.map(jobHtml).join('')
        : '<p class="ce-note">No jobs yet. Import a JSON above — it queues immediately.</p>';
      const active = d.jobs.some(j => ['queued','running'].includes(j.state));
      clearTimeout(timer);
      if (active) timer = setTimeout(refresh, 3000);
    } catch (e) { jobsBox.innerHTML = `<p class="ce-note error">${esc(e.message)}</p>`; }
  }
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
      ? `Proxy ON · ${d.masked} · source: ${d.source}`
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
      const d = await call('/api/clip-extractor/proxy/test', {url: url.value.trim()});
      note.textContent = 'Proxy OK · exit IP ' + d.exit_ip;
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
