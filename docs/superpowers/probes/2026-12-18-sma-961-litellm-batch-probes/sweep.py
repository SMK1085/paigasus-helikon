import json,urllib.request
f=lambda n,d:{"type":"function","function":{"name":n,"description":d,"parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}
T=[f("get_weather","Get the current weather for a city."),f("get_time","Get the current time in a city.")]
W=T[:1]
res=[]
for qn,(q,tools) in enumerate([("What is the weather in Berlin and in Paris?",W),("Weather in Berlin and Paris?",W),("What is the weather and the time in Berlin?",T),("Get the weather in Berlin and the weather in Paris.",W)]):
 for sysm in (None,"Call the tools immediately. Keep your reasoning to one short sentence."):
  for seed in (1,2,3,4):
   b=dict(model="batch-ollama",stream=True,stream_options={"include_usage":True},seed=seed,tools=tools,messages=([{"role":"system","content":sysm}] if sysm else [])+[{"role":"user","content":q}])
   raw=urllib.request.urlopen(urllib.request.Request("http://localhost:4961/v1/chat/completions",json.dumps(b).encode(),{"content-type":"application/json","authorization":"Bearer sk-1234"})).read().decode()
   L=[l for l in raw.splitlines() if l.startswith("data: ")]
   m=max([len((json.loads(l[6:])["choices"][0]["delta"].get("tool_calls") or [])) for l in L if l[6]=="{" and json.loads(l[6:])["choices"]]+[0])
   c=[[ (t["function"]["name"],t["function"]["arguments"]) for t in json.loads(l[6:])["choices"][0]["delta"]["tool_calls"]] for l in L if '"tool_calls":[' in l]
   res.append((len(raw),len(L),m,qn,bool(sysm),seed,c))
for r in sorted(res): print(r)
