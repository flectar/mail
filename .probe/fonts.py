import struct,glob,unicodedata
from fontTools.ttLib import TTCollection,TTFont
f=TTCollection("/System/Library/Fonts/Apple Color Emoji.ttc",lazy=True).fonts[0]
d=f.reader["sbix"]; n=struct.unpack(">L",d[4:8])[0]; g=f["maxp"].numGlyphs; o=struct.unpack(">L",d[8:12])[0]
at=struct.unpack(f">{g+1}L",d[o+4:o+4+4*(g+1)]); order=f.getGlyphOrder(); by={}
for c,name in f.getBestCmap().items(): by.setdefault(name,[]).append(hex(c))
flip=[(order[i],by.get(order[i]),order[struct.unpack(">H",d[o+at[i]+8:o+at[i]+10])[0]]) for i in range(g) if at[i+1]>at[i] and d[o+at[i]+4:o+at[i]+8]==b"flip"]
print("flip",len(flip),flip)
want=[0x2764,0x2665,0x263a,0x2639,0x231a,0x260e,0x2600,0x2601,0x2602,0x2708,0x2709,0x270f,0x2714,0x2716,0x2728,0x26a0,0x26a1,0x2611,0x2660,0x27a1,0x2b05,0x2b50,0x203c,0x2122,0x2139,0x1f600]
for p in sorted(glob.glob("/System/Library/Fonts/**/*.tt[fc]",recursive=True)+glob.glob("/System/Library/Fonts/**/*.otf",recursive=True)):
    try: t=TTCollection(p,lazy=True).fonts[0] if p.endswith("c") else TTFont(p,lazy=True); c=t.getBestCmap()
    except Exception as e: continue
    has=[hex(x)[2:] for x in want if x in c]
    if len(has)>3 or 0x2764 in c or 0x231a in c: print(p.split("/")[-1],"|",t["name"].getDebugName(1),len(has),has)
