import re,sys,urllib.request
from pathlib import Path
from fontTools.ttLib import TTFont
F=Path(r"C:\Windows\Fonts"); t=urllib.request.urlopen("https://www.unicode.org/Public/17.0.0/ucd/emoji/emoji-data.txt",timeout=60).read().decode()
sets={}
for a,b,p in re.findall(r"(?m)^([0-9A-F]+)(?:\.\.([0-9A-F]+))?\s*;\s*(\w+)",t): sets.setdefault(p,set()).update(range(int(a,16),int(b or a,16)+1))
for file in ("seguiemj.ttf","seguisym.ttf","segoeui.ttf","SegUIVar.ttf","SegoeIcons.ttf"):
    if not (F/file).exists(): print(file,"isn't there"); continue
    f=TTFont(F/file,lazy=True); n=f["name"]; cmap=f.getBestCmap()
    print(f"== {file} {(F/file).stat().st_size} bytes, {n.getDebugName(1)}, {n.getDebugName(5)}, tables {' '.join(f.keys())}")
    if "COLR" in f: print("   table sizes COLR",f.reader.tables["COLR"].length,"glyf",f.reader.tables["glyf"].length if "glyf" in f else 0)
    v0,v1,ver=set(),set(),None
    if "COLR" in f:
        c=f["COLR"]; ver=c.version
        if ver==0: v0=set(c.ColorLayers)
        else:
            t2=c.table; v0={r.BaseGlyph for r in t2.BaseGlyphRecordArray.BaseGlyphRecord} if t2.BaseGlyphRecordArray else set()
            v1={r.BaseGlyph for r in t2.BaseGlyphList.BaseGlyphPaintRecord} if t2.BaseGlyphList else set()
            print("   clips",len(t2.ClipList.clips) if t2.ClipList else 0)
        print("   COLR version",ver,"glyphs of version 0:",len(v0),"of version 1:",len(v1),"both:",len(v0&v1))
    for p in ("Emoji_Presentation","Emoji"):
        have=[c for c in sorted(sets[p]) if c in cmap]
        print(f"   {p}: {len(sets[p])}, there {len(have)}, v0 {sum(cmap[c] in v0 for c in have)}, v1 {sum(cmap[c] in v1 for c in have)}, neither {sum(cmap[c] not in v0|v1 for c in have)}; missing",*[f"{c:X}" for c in sorted(sets[p]) if c not in cmap][:30])
    for c in (0x1F9FF,0x1F534,0x1F600,0x2764,0x260E,0x263A,0x2665,0x31,0xA9,0x20): print(f"   U+{c:X}: {cmap.get(c)} v0 {cmap.get(c) in v0} v1 {cmap.get(c) in v1}")
