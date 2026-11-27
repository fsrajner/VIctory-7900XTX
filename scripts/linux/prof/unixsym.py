import collections, subprocess, sys
maps, samples = sys.argv[1], sys.argv[2]
names = {}
if len(sys.argv) > 3:
    for l in open(sys.argv[3]):
        p = l.split(None, 1); names[p[0]] = p[1].strip() if len(p) > 1 else ""
regs=[]
for l in open(maps):
    p=l.split(maxsplit=5)
    if len(p)>5 and p[5].strip().startswith("/") and (".so" in p[5] or "/bin/wineserver" in p[5]):
        lo,hi=(int(x,16) for x in p[0].split("-")); regs.append((lo,hi,int(p[2],16),p[5].strip().replace("/run/host/","/")))
c=collections.Counter(); thr=collections.defaultdict(collections.Counter); tot=0
for l in open(samples):
    t,ip=l.split(); ip=int(ip,16); tot+=1
    for lo,hi,off,path in regs:
        if lo<=ip<hi: c[(path,ip-lo+off)]+=1; thr[(path,ip-lo+off)][names.get(t,t)]+=1; break
bypath=collections.defaultdict(list)
for (path,o),k in c.items(): bypath[path].append(o)
fn=collections.Counter(); fthr=collections.defaultdict(collections.Counter)
import os
for path,lst in bypath.items():
    if not os.path.exists(path):
        for o in lst: fn[path.rsplit("/",1)[-1]+":?"]+=c[(path,o)]
        continue
    out=subprocess.run(["llvm-symbolizer","--obj",path,"--no-inlines","--output-style=JSON"],input="\n".join(hex(o) for o in lst),capture_output=True,text=True).stdout.strip().split("\n")
    import json; out=[ (json.loads(x).get("Symbol") or [{}])[0].get("FunctionName","?") for x in out]
    for j,o in enumerate(lst):
        name=path.rsplit('/',1)[-1]+":"+out[j]; fn[name]+=c[(path,o)]; fthr[name].update(thr[(path,o)])
for f,k in fn.most_common(25): print(f"{100*k/tot:5.2f}% {f[:70]:70} {', '.join(f'{n} {v}' for n,v in fthr[f].most_common(2))}")
