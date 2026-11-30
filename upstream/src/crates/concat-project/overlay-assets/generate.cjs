// SPDX-License-Identifier: CC0-1.0
const fs=require("node:fs"),path=require("node:path");
function asset(id,w,h){
const raw=new Uint8Array(h*(w+1));
const palette=[],alpha=[];
for(let i=0;i<16;i++){let r=255,g=255,b=255,a=i*17;if(id==="torn-paper"){r=231+i;g=220+i;b=197+i;a=i===0?0:255}else if(id==="masking-tape"){r=218;g=207;b=176;a=Math.round(i*13)}else if(id==="brush-stroke"){r=244;g=176;b=20}else if(id==="handdrawn-arrow"){r=239;g=54;b=42}else if(id==="soft-vignette"){r=g=b=0}palette.push(r,g,b);alpha.push(a)}
const noise=(x,y)=>{let v=Math.imul(x+111,374761393)^Math.imul(y+137,668265263);v=Math.imul(v^(v>>>13),1274126177);return ((v^(v>>>16))>>>0)/4294967295};
function seg(x,y,a,b,c,d){const dx=c-a,dy=d-b,t=Math.max(0,Math.min(1,((x-a)*dx+(y-b)*dy)/(dx*dx+dy*dy)));return Math.hypot(x-a-t*dx,y-b-t*dy)}
for(let j=0;j<h;j++)for(let i=0;i<w;i++){const x=(i+.5)/w,y=(j+.5)/h,n=noise(i,j),n2=noise(i>>3,j>>3);let p=0;
if(id==="torn-paper"&&x>.035+.006*Math.sin(y*40)&&x<.965+.006*Math.sin(y*58)&&y>.09+.013*Math.sin(x*56)+.014*(n2-.5)&&y<.91+.017*Math.sin(x*46)+.014*(n2-.5))p=9+Math.floor(n*6);
if(id==="masking-tape"&&x>.05+.012*Math.sin(y*55)&&x<.95+.012*Math.sin(y*53)&&y>.24+.01*Math.sin(x*32)&&y<.76+.014*Math.sin(x*40))p=11+Math.floor(n*4);
if(id==="brush-stroke"&&x>.03&&x<.97&&Math.abs(y-.5-.038*Math.sin(x*15))<.25*Math.min(1,x*12,(1-x)*12)+.045*(n2-.5))p=n<.035?5:12+Math.floor(n*3);
if(id==="handdrawn-arrow"&&Math.min(seg(x,y,.1,.76,.84,.2),seg(x,y,.84,.2,.57,.26),seg(x,y,.84,.2,.78,.51))<.024+.003*Math.sin(x*54))p=15;
if(id==="corner-frame"){const X=Math.min(x,1-x),Y=Math.min(y,1-y);if((X>.035&&X<.22&&Y>.045&&Y<.057)||(Y>.045&&Y<.24&&X>.035&&X<.043))p=15}
if(id==="soft-vignette"){const d=Math.hypot((x-.5)*1.6,(y-.5)*1.6);p=Math.max(0,Math.min(15,Math.round(Math.max(0,(d-.38)/.75)**1.8*14)))}
raw[j*(w+1)+i+1]=p;
}
const u32=n=>[(n>>>24)&255,(n>>>16)&255,(n>>>8)&255,n&255];const ct=Array.from({length:256},(_,n)=>{let c=n;for(let i=0;i<8;i++)c=c&1?0xedb88320^(c>>>1):c>>>1;return c>>>0});
function chunk(name,data){const t=Array.from(name,c=>c.charCodeAt(0));let c=0xffffffff;for(const v of t)c=ct[(c^v)&255]^(c>>>8);for(const v of data)c=ct[(c^v)&255]^(c>>>8);return [...u32(data.length),...t,...data,...u32((c^0xffffffff)>>>0)]}
const z=[0x78,0x01];let a=1,b=0;for(let i=0;i<raw.length;i+=65535){const n=Math.min(65535,raw.length-i);z.push(i+n===raw.length?1:0,n&255,n>>>8,(~n)&255,((~n)>>>8)&255);for(let k=i;k<i+n;k++){const v=raw[k];z.push(v);a=(a+v)%65521;b=(b+a)%65521}}z.push(...u32((b<<16)|a));
return [137,80,78,71,13,10,26,10,...chunk("IHDR",[...u32(w),...u32(h),8,3,0,0,0]),...chunk("PLTE",palette),...chunk("tRNS",alpha),...chunk("IDAT",z),...chunk("IEND",[])];
}
const defs=[["torn-paper","Torn paper","Paper & Editorial",512,256],["masking-tape","Masking tape","Paper & Editorial",384,192],["brush-stroke","Brush stroke","Highlights & Graphics",512,192],["handdrawn-arrow","Hand-drawn arrow","Highlights & Graphics",384,256],["corner-frame","Corner frame","Frames & Borders",512,288],["soft-vignette","Soft vignette","Light & Atmosphere",512,288]];
for(const [id,,,w,h] of defs)fs.writeFileSync(path.join(__dirname,id+".png"),Buffer.from(asset(id,w,h)));
