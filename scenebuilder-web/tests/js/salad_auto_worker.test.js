/* Offline DOM harness executes the actual production UI script. */
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const html = fs.readFileSync(path.join(__dirname, '../../app/modules/concat/templates/cloud_render.html'), 'utf8');
class Element {
  constructor(id) { this.id=id; this.dataset={}; this.value=''; this.checked=false; this.disabled=false; this.hidden=false; this.textContent=''; this.events={}; this.children=[]; this.classList={toggle(){}}; }
  addEventListener(name, fn) { this.events[name]=fn; }
  setAttribute() {}
  replaceChildren(...nodes) { this.children=nodes; }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.children.push(node); }
  showModal() { this.open=true; }
  close() { this.open=false; }
  focus() {}
}
const dom=Object.fromEntries([...html.matchAll(/id="([^"]+)"/g)].map(x=>[x[1],new Element(x[1])]));
for(const match of html.matchAll(/<input\s+([^>]+)>/g)){
 const attrs=match[1], id=/id="([^"]+)"/.exec(attrs)?.[1];
 if(!id)continue;
 for(const attr of ['min','max','value'])dom[id][attr]=new RegExp(attr+'="([^"]+)"').exec(attrs)?.[1]||'';
 dom[id].previousElementSibling={textContent:id};
}
dom['cloud-render'].dataset={csrf:'offline-test',initialTab:'production',admin:'1'};
dom['cr-sync-drive'].textContent='Sync Drive';
const tabs=['production','media','gpu'].map(tab=>{const element=new Element(tab);element.dataset.tab=tab;return element;});
let config={auto_start:false,auto_shutdown:false,idle_timeout_minutes:5,concurrency:1,image_pull_threshold:8,image_pull_seconds:20,salad_max_reallocations:3,salad_reallocate_cooldown:30};
let saved=null, retryCalls=0, observed="", idleStatus="busy", activeCounts={rendering:1,uploading:1,gpu_ready:1,delivering:1};
let driveSource='', syncCalls=0, releaseSync=null, holdSync=false, failSync=false;
const context={
 document:{hidden:false,getElementById:id=>dom[id],createElement:tag=>new Element(tag),querySelectorAll:()=>tabs},
 window:{setInterval(){},confirm:()=>true,location:{origin:'https://fixture.example'}}, URL, console,
 fetch:async(url, options={})=>{
  let data={};
  if(url.endsWith('/config')){
   if(options.method==='POST'){saved=JSON.parse(options.body); config={...config,...saved};}
   data=config;
  }else if(url.endsWith('/media'))data={items:[]};
  else if(url.endsWith('/production'))data={state:'running',active:4,concurrency:1,...activeCounts,items:[],worker:{...config,salad_worker_status:'checking_download',salad_observed_status:observed,salad_worker_progress:5,salad_reallocations:0,salad_idle_status:idleStatus}};
  else if(url.endsWith('/auto-retry'))retryCalls++;
  else if(url.includes('/gpu/worker/'))data={ok:true};
  else if(url.endsWith('/production/drive-source')) {
   if(options.method==='POST') driveSource=JSON.parse(options.body).link;
   data={link:driveSource};
  } else if(url.endsWith('/production/sync-drive')) {
   syncCalls++;
   if(holdSync) await new Promise(resolve=>{releaseSync=resolve;});
   if(failSync) return {ok:false,headers:{get:()=> 'application/json'},json:async()=>({detail:'Drive permission denied'})};
   data={added:1,duplicates:2,failed:0};
  }
  return {ok:true,headers:{get:()=> 'application/json'},json:async()=>data};
 }
};
const flush=()=>new Promise(resolve=>setImmediate(resolve));
(async()=>{
 assert.match(html,/<details class="cr-card" id="cr-connection-setup">/,'connection setup starts collapsed');
 vm.runInNewContext(fs.readFileSync(path.join(__dirname,'../../app/modules/concat/assets/cloud_render.js'),'utf8'),context);
 await flush();
 assert.equal(dom['cr-connection-setup'].open,true,'incomplete setup expands');
 assert.equal(dom['cr-pull-threshold'].value,'8');
 assert.equal(dom['cr-pull-seconds'].value,'20');
 assert.equal(dom['cr-sync-drive'].disabled,true,'no saved link disables sync');
 dom['cr-auto-start'].value='automatic';
 dom['cr-auto-start'].events.change();
 assert.equal(dom['cr-manual-start'].disabled,true);
 assert.equal(dom['cr-manual-stop'].disabled,true);
 dom['cr-pull-threshold'].value='12';
 dom['cr-pull-seconds'].value='35';
 await dom['cr-threshold-plus'].onclick();
 assert.equal(dom['cr-pull-threshold'].value,'13');
 await dom['cr-threshold-minus'].onclick();
 await dom['cr-timer-plus'].onclick();
 assert.match(dom['cr-health-rule'].textContent,/12% within 36 seconds/);
 assert.match(dom['cr-health-rule'].textContent,/3 attempts per cycle.*5 minutes.*retry automatically/);
 await dom['cr-timer-minus'].onclick();
 dom['cr-salad-organization'].value='org-one';
 await dom['cr-save-automation'].onclick();
 assert.equal(saved.auto_start,true);
 assert.equal(saved.image_pull_threshold,12);
 assert.equal(saved.image_pull_seconds,35);
 assert.match(html,/Automatic shutdown: 1 minute/);
 config={...config,endpoint:'https://test.salad.cloud',salad_key_saved:true,worker_key_saved:true,auto_shutdown_ready:true};
 dom['cr-salad-organization'].value='org-one';
 dom['cr-endpoint'].value=config.endpoint;
 await dom['cr-save-gpu'].onclick();
 assert.equal(saved.salad_organization,'org-one');
 assert.equal(dom['cr-connection-setup'].open,false,'complete setup collapses');
 saved=null;
 dom['cr-pull-threshold'].value='101';
 await dom['cr-save-automation'].onclick();
 assert.equal(saved,null,'invalid input never reaches API');
 assert.equal(dom['cr-message'].dataset.error,'1');
 tabs[0].events.click();
 await flush();
 assert.match(dom['cr-auto-worker-status'].textContent,/checking download.*image 5%.*reallocations 0\/3/);
 assert.match(dom['cr-queue-state'].textContent,/Rendering 1\/1.*Uploading 1.*GPU Ready 1.*Delivering 1/);
 idleStatus="countdown";
 activeCounts={rendering:0,uploading:0,gpu_ready:0,delivering:0};
 for(const [state,label] of [["stopped","Stopped"],["starting","Starting"],["stopping","Stopping"],["disconnected","Disconnected"]]){
  observed=state;tabs[0].events.click();await flush();
  assert.equal(dom['cr-auto-worker-status'].textContent,"Automatic · "+label);
 }
 observed="ready";tabs[0].events.click();await flush();
 assert.equal(dom['cr-auto-worker-status'].textContent,"Automatic · Ready · Shutdown countdown");
 activeCounts.rendering=1;tabs[0].events.click();await flush();
 assert.equal(dom['cr-auto-worker-status'].textContent,"Automatic · Ready · Processing");
 dom['cr-auto-start'].value='manual';
 dom['cr-auto-start'].events.change();
 assert.equal(dom['cr-manual-start'].disabled,false);
 await dom['cr-manual-start'].onclick();
 await dom['cr-manual-stop'].onclick();
 await dom['cr-auto-retry'].onclick();
 assert.equal(retryCalls,1);
 assert.match(html,/Download Report \(.txt\)/);
 assert.doesNotMatch(html,/id="cr-resource-dialog"/,'report-only scope has no resource popup');
 dom['cr-report-hours'].value='168';
 dom['cr-report-hours'].events.change();
 assert.equal(dom['cr-download-report'].href,'/api/cloud-render/metrics/report?hours=168');
 await dom['cr-edit-drive-source'].onclick();
 assert.equal(dom['cr-drive-source-dialog'].open,true);
 dom['cr-saved-drive-link'].value='https://drive.google.com/drive/folders/saved-folder';
 await dom['cr-drive-source-form'].onsubmit({preventDefault(){}});
 assert.equal(driveSource,'https://drive.google.com/drive/folders/saved-folder');
 assert.equal(syncCalls,0,'saving never triggers scan');
 assert.equal(dom['cr-sync-drive'].disabled,false);
 assert.equal(dom['cr-drive-source-dialog'].open,false);
 dom['cr-drive-link'].value='https://drive.google.com/file/d/manual-file/view';
 holdSync=true;
 const pending=dom['cr-sync-drive'].onclick();
 await flush();
 assert.equal(dom['cr-sync-drive'].disabled,true);
 assert.equal(dom['cr-scan'].disabled,true);
 assert.equal(dom['cr-edit-drive-source'].disabled,true);
 assert.match(dom['cr-sync-drive'].textContent,/Syncing/);
 await dom['cr-sync-drive'].onclick();
 assert.equal(syncCalls,1,'double click does not issue a second request');
 releaseSync(); await pending;
 assert.match(dom['cr-drive-source-state'].textContent,/1 added.*2 duplicates.*0 failed/);
 assert.equal(dom['cr-drive-link'].value,'https://drive.google.com/file/d/manual-file/view');
 assert.equal(dom['cr-sync-drive'].disabled,false);
 holdSync=false; failSync=true;
 await dom['cr-sync-drive'].onclick();
 assert.equal(dom['cr-sync-drive'].disabled,false,'errors restore controls');
 assert.match(dom['cr-drive-source-state'].textContent,/permission denied/);
 assert.equal(dom['cr-sync-drive'].textContent,'Sync Drive');
 dom['cr-report-hours'].value='999';
 dom['cr-report-hours'].events.change();
 assert.equal(dom['cr-download-report'].href,'/api/cloud-render/metrics/report?hours=168');
 console.log('PASS: setup expansion/collapse, automation spinners, rule summary, input persistence/validation, manual controls and API progress');
})().catch(error=>{console.error(error);process.exitCode=1;});
