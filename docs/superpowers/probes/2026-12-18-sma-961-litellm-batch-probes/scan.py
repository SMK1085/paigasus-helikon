import json,sys,glob
for f in sorted(glob.glob("out/*.raw")):
  n=0;b=[];last=None
  for l in open(f):
    if not l.startswith("data: {"): continue
    d=json.loads(l[6:]);n+=1;k=[]
    for c in d.get("choices",[])[:1]:
      x=c.get("delta") or {}
      if x.get("content"):k.append("text")
      if x.get("reasoning_content") or x.get("reasoning"):k.append("reason")
      for t in x.get("tool_calls") or []:k.append("tool:%s:%s:%s"%(t.get("index"),t["function"].get("name"),t["function"].get("arguments")))
    if d.get("usage"):k.append("usage")
    if len(k)>1:b.append((n,k))
  print(f,"chunks",n,"batches",len(b),b[:4])
