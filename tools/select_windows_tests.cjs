// Select existing Windows regression groups from the last successful build tree.
const {execFileSync}=require("node:child_process");
const fs=require("node:fs");
const assert=require("node:assert/strict");
function classify(paths,full=false){
  const all=["effects","gpu","project","mcp","tunnel","host"];
  const selected=new Set();
  const add=(...groups)=>groups.forEach(g=>selected.add(g));
  if(full)return all;
  for(const p of paths){
    if(/^(README\.md|CONTRIBUTING\.md|docs\/|upstream\/docs\/|scenebuilder-web\/|\.github\/release-requests\/)/.test(p))continue;
    if(/^upstream\/src\/crates\/concat-effects\//.test(p)){add("effects","project");continue}
    if(/^upstream\/src\/crates\/concat-project\//.test(p)){add("project","host","mcp");if(/gpu_captions|motion_wire|model\.rs|canvas_motion|physics_motion/.test(p))add("gpu","effects");continue}
    if(/^upstream\/src\/crates\/concat-host\//.test(p)){add("host","project","mcp");continue}
    if(/^upstream\/src\/crates\/concat-(api|mcp)\//.test(p)){add("mcp","tunnel");continue}
    if(/^(scenebuilder_gpu\/|cloud_render\/scenebuilder\/)/.test(p)){add("gpu");continue}
    const prefix="upstream/src/crates/concat/";
    if(p.startsWith(prefix)){
      const f=p.slice(prefix.length);
      if(/^(src\/chatgpt_tunnel\.rs|ui\/dialogs\/settings\.slint|src\/panes\/settings\.rs|src\/prefs\.rs)$/.test(f)){add("mcp","tunnel");continue}
      if(/^(src\/(cloud_gpu[^/]*\.rs|gpu_queue_model\.rs|concat_gpu_client\.ps1)|ui\/dialogs\/cloud-gpu\.slint|tests\/test_(gpu|cloud_gpu|home_gpu|offline_zip|render_contract)[^/]*)$/.test(f)){add("gpu");continue}
      if(/^(ui\/(theme|primitives)\/|ui\/(icons|i18n)\.slint$|src\/(i18n|fonts|format)\.rs$)/.test(f))continue;
      if(/^(ui\/(timeline\/|inspector\/|workspace\/(canvas|animation|keyframes|timeline|particle|caption)[^/]*\.slint)|src\/panes\/(timeline|captions|project)\.rs$|src\/studio\/(transition_duration|caption_preview|bulk_presets|particle_bulk)\.rs$)/.test(f)){add("project","effects");continue}
      if(/^(ui\/(start\.slint|dialogs\/project\.slint)|src\/panes\/start\.rs|tests\/test_(home_project|recent_projects)[^/]*)$/.test(f)){add("host","project","gpu");continue}
    }
    return all;
  }
  return all.filter(g=>selected.has(g));
}
const groups=["effects","gpu","project","mcp","tunnel","host"];
const cases=[
  [
    [],
    []
  ],
  [
    [
      "scenebuilder-web/main.py",
      ".github/release-requests/windows-build-only.txt"
    ],
    []
  ],
  [
    [
      "upstream/src/crates/concat/src/chatgpt_tunnel.rs"
    ],
    [
      "mcp",
      "tunnel"
    ]
  ],
  [
    [
      "upstream/src/crates/concat/ui/theme/dark.slint"
    ],
    []
  ],
  [
    [
      "upstream/src/crates/concat/src/cloud_gpu_queue.rs"
    ],
    [
      "gpu"
    ]
  ],
  [
    [
      "upstream/src/crates/concat-project/src/model.rs"
    ],
    [
      "effects",
      "gpu",
      "project",
      "mcp",
      "host"
    ]
  ],
  [
    [
      "upstream/src/crates/concat/src/main.rs"
    ],
    [
      "effects",
      "gpu",
      "project",
      "mcp",
      "tunnel",
      "host"
    ]
  ],
  [
    [
      "upstream/src/Cargo.lock"
    ],
    [
      "effects",
      "gpu",
      "project",
      "mcp",
      "tunnel",
      "host"
    ]
  ],
  [
    [
      ".github/workflows/concat-windows.yml"
    ],
    [
      "effects",
      "gpu",
      "project",
      "mcp",
      "tunnel",
      "host"
    ]
  ],
  [
    [
      "upstream/src/crates/concat/src/chatgpt_tunnel.rs",
      "scenebuilder_gpu/concat_gpu_client.ps1"
    ],
    [
      "gpu",
      "mcp",
      "tunnel"
    ]
  ]
];
for(const [paths,expected] of cases)assert.deepEqual(classify(paths),expected);
assert.deepEqual(classify([],true),groups);
if(process.argv.includes("--self-test")){console.log("Windows test selector: "+(cases.length+1)+" cases passed");process.exit(0);}
let selected=groups, baseline="", reason="Full verification requested";
const run=(cmd,args)=>execFileSync(cmd,args,{encoding:"utf8",maxBuffer:32*1024*1024,stdio:["ignore","pipe","pipe"]});
if(process.env.FULL_VERIFICATION!=="true"){
  try{
    const runs=JSON.parse(run("gh",["api","--method","GET","repos/"+process.env.GITHUB_REPOSITORY+"/actions/workflows/concat-windows.yml/runs","-f","branch="+process.env.GITHUB_REF_NAME,"-f","status=success","-f","per_page=30"])).workflow_runs;
    const prior=runs.find(r=>String(r.id)!==process.env.GITHUB_RUN_ID && r.head_branch===process.env.GITHUB_REF_NAME && r.conclusion==="success" && r.head_repository?.full_name===process.env.GITHUB_REPOSITORY && Number(r.id)<Number(process.env.GITHUB_RUN_ID));
    if(!prior||! /^[a-f0-9]{40}$/.test(prior.head_sha))throw Error("No earlier successful build on this branch");
    baseline=prior.head_sha;
    run("git",["fetch","--no-tags","--depth=1","origin",baseline]);
    const changed=run("git",["diff","--name-only","--no-renames","-z",baseline,process.env.GITHUB_SHA,"--"]).split("\0").filter(Boolean);
    selected=classify(changed);
    reason="Compared with successful run "+prior.id+" ("+baseline+"), "+changed.length+" changed paths";
    console.log(reason);
    for(const path of changed)console.log(JSON.stringify(path));
  }catch(err){reason="Baseline unavailable; all groups selected";console.log(reason);selected=groups;}
}
console.log("Regression groups: "+(selected.join(", ")||"none"));
const post=selected.filter(g=>["project","mcp","tunnel","host"].includes(g));
fs.appendFileSync(process.env.GITHUB_OUTPUT,groups.map(g=>g+"="+selected.includes(g)).join("\n")+"\npost_tests="+(post.length>0)+"\npost_matrix="+JSON.stringify(post.length?post:["none"])+"\n");
fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY,"### Windows test selection\n"+reason+"\n\nSelected groups: "+(selected.join(", ")||"none (mandatory packaging and smoke only)")+"\n");
