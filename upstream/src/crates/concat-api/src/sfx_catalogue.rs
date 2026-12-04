// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared built-in sound bytes, metadata and synthesis; no editor or API dependencies.
pub const RATE:u32=48000;

#[derive(Clone,Copy)]
pub enum Voice{Whoosh,Impact,Click,Pop,Chime,Riser,Bundled(&'static [u8],&'static str)}
#[derive(Clone,Copy)]
pub struct Sound{pub id:&'static str,pub name:&'static str,pub category:&'static str,pub ms:u32,pub gain:f64,pub voice:Voice}
pub const SOUNDS:[Sound;56]=[
    Sound{id:"sfx.whoosh",name:"Soft Whoosh",category:"Transitions",ms:520,gain:0.26,voice:Voice::Whoosh},
    Sound{id:"sfx.impact",name:"Deep Impact",category:"Impact",ms:780,gain:0.20,voice:Voice::Impact},
    Sound{id:"sfx.click",name:"Subtle Click",category:"UI",ms:95,gain:0.22,voice:Voice::Click},
    Sound{id:"sfx.pop",name:"Soft Pop",category:"Accent",ms:220,gain:0.25,voice:Voice::Pop},
    Sound{id:"sfx.chime",name:"Bright Chime",category:"Accent",ms:920,gain:0.18,voice:Voice::Chime},
    Sound{id:"sfx.riser",name:"Short Riser",category:"Transitions",ms:1500,gain:0.19,voice:Voice::Riser},
    Sound{id:"sfx.pack-whoosh-01",name:"Quick Whoosh",category:"Transitions",ms:424,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/whoosh.ogg")},
    Sound{id:"sfx.pack-whoosh-02",name:"Air Sweep 01",category:"Transitions",ms:397,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs830856.ogg")},
    Sound{id:"sfx.pack-whoosh-03",name:"Air Sweep 02",category:"Transitions",ms:588,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs810485.ogg")},
    Sound{id:"sfx.pack-whoosh-04",name:"Fast Whoosh",category:"Transitions",ms:170,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs393811.ogg")},
    Sound{id:"sfx.pack-whoosh-05",name:"Long Swoosh",category:"Transitions",ms:3999,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-264777-swoosh.ogg")},
    Sound{id:"sfx.pack-whoosh-06",name:"Wide Swoosh",category:"Transitions",ms:2136,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-169867-swoosh.ogg")},
    Sound{id:"sfx.pack-whoosh-07",name:"Fast Chop",category:"Transitions",ms:477,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-07.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-127197-fast-simple-chop-5-aif.ogg")},
    Sound{id:"sfx.pack-whoosh-08",name:"Quick Air Sweep",category:"Transitions",ms:279,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/whoosh-08.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/whoosh/fs-683101-quick-woosh.ogg")},
    Sound{id:"sfx.pack-transition-01",name:"Swipe",category:"Transitions",ms:836,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-702773-swipe-wav.ogg")},
    Sound{id:"sfx.pack-transition-02",name:"Short Swoosh",category:"Transitions",ms:301,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-786514-swoosh-v2.ogg")},
    Sound{id:"sfx.pack-transition-03",name:"Cyberpunk Hologram",category:"Transitions",ms:1798,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-856168-cyberpunk-glitch-hologram-tran.ogg")},
    Sound{id:"sfx.pack-transition-04",name:"Broomstick Sweep",category:"Transitions",ms:359,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-816262-broomstick-whoosh-3-quiet-okm1.ogg")},
    Sound{id:"sfx.pack-transition-05",name:"Swipe Sequence",category:"Transitions",ms:3668,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-850347-swipe-various.ogg")},
    Sound{id:"sfx.pack-transition-06",name:"Medium Woosh",category:"Transitions",ms:1497,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/fs-683096-woosh.ogg")},
    Sound{id:"sfx.pack-transition-07",name:"Digital Maximize",category:"Transitions",ms:500,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-07.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/kenney-interface-maximize-005.ogg")},
    Sound{id:"sfx.pack-transition-08",name:"Digital Minimize",category:"Transitions",ms:252,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/transition-08.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/transition/kenney-interface-minimize-001.ogg")},
    Sound{id:"sfx.pack-riser-01",name:"Short Build",category:"Transitions",ms:2014,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/riser.ogg")},
    Sound{id:"sfx.pack-riser-02",name:"Riser 02",category:"Transitions",ms:2018,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs867126.ogg")},
    Sound{id:"sfx.pack-riser-03",name:"Short Tension Riser",category:"Transitions",ms:2459,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-685256-riser-sound-effect-short-wav.ogg")},
    Sound{id:"sfx.pack-riser-04",name:"Scary Riser 01",category:"Transitions",ms:5968,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-396161-scary-hits-risers-001.ogg")},
    Sound{id:"sfx.pack-riser-05",name:"Scary Riser 02",category:"Transitions",ms:5978,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-396160-scary-hits-risers-002.ogg")},
    Sound{id:"sfx.pack-riser-06",name:"Rewind",category:"Transitions",ms:5998,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-174363-rewind.ogg")},
    Sound{id:"sfx.pack-riser-07",name:"Echo Chromatic Riser",category:"Transitions",ms:5965,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-07.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/fs-464250-echo-chromatic-riser-wav.ogg")},
    Sound{id:"sfx.pack-riser-08",name:"Digital Phaser Up",category:"Transitions",ms:407,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/riser-08.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/riser/kenney-digital-phaserup1.ogg")},
    Sound{id:"sfx.pack-impact-01",name:"Compact Impact",category:"Impact",ms:271,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/impact.ogg")},
    Sound{id:"sfx.pack-impact-02",name:"Impact 02",category:"Impact",ms:747,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs524817.ogg")},
    Sound{id:"sfx.pack-impact-03",name:"Impact 03",category:"Impact",ms:260,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs745291.ogg")},
    Sound{id:"sfx.pack-impact-04",name:"Cinematic Impact",category:"Impact",ms:3997,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs-177242-cinematic-impact.ogg")},
    Sound{id:"sfx.pack-impact-05",name:"Dramatic Hit",category:"Impact",ms:3978,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/fs-222517-dramatic-hit.ogg")},
    Sound{id:"sfx.pack-impact-06",name:"Soft Heavy Impact",category:"Impact",ms:527,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/impact-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/impact/kenney-impact-impactsoft-heavy-000.ogg")},
    Sound{id:"sfx.pack-typing-01",name:"Typing",category:"Typography",ms:3994,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-323432-typing.ogg")},
    Sound{id:"sfx.pack-typing-02",name:"Keyboard Typing 01",category:"Typography",ms:3994,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-79388-keyboard-typing-wav.ogg")},
    Sound{id:"sfx.pack-typing-03",name:"Digital Typing",category:"Typography",ms:1000,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-416777-digital-typing-wav.ogg")},
    Sound{id:"sfx.pack-typing-04",name:"Data Reveal",category:"Typography",ms:2030,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-511418-data-reveal-sound.ogg")},
    Sound{id:"sfx.pack-typing-05",name:"Keyboard Typing 02",category:"Typography",ms:3799,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/typing-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/typing/fs-447909-keyboard-typing.ogg")},
    Sound{id:"sfx.pack-pop-01",name:"Compact Pop",category:"Accent",ms:113,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/pop.ogg")},
    Sound{id:"sfx.pack-pop-02",name:"Pop 02",category:"Accent",ms:92,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs527522.ogg")},
    Sound{id:"sfx.pack-pop-03",name:"Pop 03",category:"Accent",ms:78,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs323738.ogg")},
    Sound{id:"sfx.pack-pop-04",name:"Pop 04",category:"Accent",ms:194,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs202230.ogg")},
    Sound{id:"sfx.pack-pop-05",name:"Pop In",category:"Accent",ms:208,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/fs-824189-pop-in-sfx.ogg")},
    Sound{id:"sfx.pack-pop-06",name:"Interface Pluck",category:"Accent",ms:97,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/pop-06.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/pop/kenney-interface-pluck-001.ogg")},
    Sound{id:"sfx.pack-click-01",name:"Compact Click",category:"UI",ms:90,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/click.ogg")},
    Sound{id:"sfx.pack-click-02",name:"Short Tick",category:"UI",ms:21,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/kit/tick.ogg")},
    Sound{id:"sfx.pack-click-03",name:"Click 03",category:"UI",ms:123,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/click/fs788933.ogg")},
    Sound{id:"sfx.pack-click-04",name:"Click 04",category:"UI",ms:73,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/tick/fs528561.ogg")},
    Sound{id:"sfx.pack-click-05",name:"Click 05",category:"UI",ms:20,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/click-05.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/tick/fs721514.ogg")},
    Sound{id:"sfx.pack-chime-01",name:"Soft Bell",category:"Accent",ms:692,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-01.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/fs-571513-soft-notifications-bell-ding-d.ogg")},
    Sound{id:"sfx.pack-chime-02",name:"Lil Pip",category:"Accent",ms:79,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-02.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/fs-634690-lil-pip.ogg")},
    Sound{id:"sfx.pack-chime-03",name:"Confirmation Chime",category:"Accent",ms:537,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-03.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/kenney-interface-confirmation-002.ogg")},
    Sound{id:"sfx.pack-chime-04",name:"Glass Chime",category:"Accent",ms:273,gain:0.25,voice:Voice::Bundled(include_bytes!("sfx_assets/chime-04.wav"), "https://raw.githubusercontent.com/Barty-Bart/motion-graphics/main/skills/sound-effects/sfx/ding/kenney-interface-glass-001.ogg")},
];
pub fn wave(s:Sound)->Vec<u8>{
    if let Voice::Bundled(bytes,_)=s.voice{return bytes.to_vec();}
    let samples=RATE*s.ms/1000;
    let data_len=samples*2;
    let mut out=Vec::with_capacity((44+data_len) as usize);
    out.extend_from_slice(b"RIFF");out.extend_from_slice(&(36+data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());out.extend_from_slice(&(RATE*2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");out.extend_from_slice(&data_len.to_le_bytes());
    let mut rng=0x6d2b79f5u32;let mut low=0.0;
    let tau=std::f64::consts::TAU;
    for i in 0..samples{
        let t=i as f64/RATE as f64;
        let x=i as f64/samples.max(1) as f64;
        rng^=rng<<13;rng^=rng>>17;rng^=rng<<5;
        let noise=(rng as f64/u32::MAX as f64)*2.0-1.0;
        low=0.94*low+0.06*noise;
        let band=noise-low;
        let v=match s.voice{
            Voice::Bundled(..)=>unreachable!(),
            Voice::Whoosh=>(0.58*band+0.42*low)*(std::f64::consts::PI*x).sin().powi(2),
            Voice::Impact=>0.78*(tau*(48.0*t+7.0*(1.0-(-9.0*t).exp()))).sin()*(-7.0*t).exp()+0.22*noise*(-40.0*t).exp(),
            Voice::Click=>(0.5*noise+0.5*(tau*1800.0*t).sin())*(-65.0*t).exp(),
            Voice::Pop=>(tau*(190.0*t+3.0*(1.0-(-30.0*t).exp()))).sin()*(-20.0*t).exp(),
            Voice::Chime=>((tau*660.0*t).sin()+0.42*(tau*990.0*t).sin()+0.18*(tau*1320.0*t).sin())*0.55*(-4.2*t).exp(),
            Voice::Riser=>(0.44*band+0.38*low+0.18*(tau*(180.0*t+340.0*t*t)).sin())*x.powi(2),
        };
        // Short fades ensure there is no discontinuity at the file edges.
        let envelope=(t/0.004).clamp(0.0,1.0)*((1.0-x)/0.08).clamp(0.0,1.0);
        let pcm=(v*envelope*0.76*i16::MAX as f64).clamp(i16::MIN as f64,i16::MAX as f64).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}
