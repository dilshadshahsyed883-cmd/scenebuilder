// SPDX-License-Identifier: CC0-1.0
const fs=require("node:fs"),path=require("node:path");
function generate(id,w,h){
const palette=[],alpha=[];
for(let i=0;i<16;i++){let rgb=[255,255,255],a=i*17;if(id==="marker-underline"||id==="highlight-circle")rgb=[246,181,26];if(id==="film-frame")rgb=[19,19,19];if(id==="warm-glow")rgb=[255,158,50];palette.push(...rgb);alpha.push(a)}
const raw=new Uint8Array((w+1)*h);
function noise(x,y){let v=Math.imul(x+111,374761393)^Math.imul(y+137,668265263);v=Math.imul(v^(v>>>13),1274126177);return ((v^(v>>>16))>>>0)/4294967295}
for(let j=0;j<h;j++)for(let i=0;i<w;i++){const x=(i+.5)/w,y=(j+.5)/h,n=noise(i,j),n2=noise(i>>3,j>>3);let p=0;
if(id==="marker-underline"&&x>.035&&x<.965&&Math.abs(y-.5-.07*Math.sin(x*6)-.03*Math.sin(x*25))<.11+.04*(n2-.5))p=13+Math.floor(n*3);
if(id==="highlight-circle"&&Math.abs(Math.hypot((x-.5)/.42,(y-.5)/.36)-1-.012*Math.sin(x*54+y*25))<.055)p=15;
if(id==="film-frame"&&(x<.04||x>.96||y<.13||y>.87)){p=15;if((x*12)%1>.18&&(x*12)%1<.74&&((y>.023&&y<.09)||(y>.91&&y<.977)))p=0;}
if(id==="dust-grain")p=n>.996?10:n>.94?1+Math.floor(n*3):0;
if(id==="film-scratches"){const c=Math.floor(x*130);if(noise(c,20)>.973&&y>.07+.24*noise(c,21)&&y<.94&&n>.25)p=3+Math.floor(n*4)}
if(id==="warm-glow"){const d=Math.hypot((x-.83)*1.1,(y-.19)*.85);p=Math.round(Math.exp(-d*d/.026)*10)}
raw[j*(w+1)+i+1]=p;
}
const u32=n=>[(n>>>24)&255,(n>>>16)&255,(n>>>8)&255,n&255],ct=Array.from({length:256},(_,n)=>{let c=n;for(let i=0;i<8;i++)c=c&1?0xedb88320^(c>>>1):c>>>1;return c>>>0});
function chunk(name,data){const t=Array.from(name,c=>c.charCodeAt(0));let c=0xffffffff;for(const v of t)c=ct[(c^v)&255]^(c>>>8);for(const v of data)c=ct[(c^v)&255]^(c>>>8);return [...u32(data.length),...t,...data,...u32((c^0xffffffff)>>>0)]}
const z=[0x78,0x01];let a=1,b=0;for(let i=0;i<raw.length;i+=65535){const n=Math.min(65535,raw.length-i);z.push(i+n===raw.length?1:0,n&255,n>>>8,(~n)&255,((~n)>>>8)&255);for(let k=i;k<i+n;k++){const v=raw[k];z.push(v);a=(a+v)%65521;b=(b+a)%65521}}z.push(...u32((b<<16)|a));
return [137,80,78,71,13,10,26,10,...chunk("IHDR",[...u32(w),...u32(h),8,3,0,0,0]),...chunk("PLTE",palette),...chunk("tRNS",alpha),...chunk("IDAT",z),...chunk("IEND",[])];
}
const defs=[["marker-underline","Marker underline","Highlights & Graphics",512,128],["highlight-circle","Highlight circle","Highlights & Graphics",384,256],["film-frame","Film frame","Frames & Borders",512,288],["dust-grain","Dust and grain","Textures",384,216],["film-scratches","Film scratches","Textures",384,216],["warm-glow","Warm glow","Light & Atmosphere",384,216]];
for(const [id,,,w,h] of defs)fs.writeFileSync(path.join(__dirname,id+".png"),Buffer.from(generate(id,w,h)));
