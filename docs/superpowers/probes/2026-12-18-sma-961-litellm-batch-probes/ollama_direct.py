import json,urllib.request,sys
for m in sys.argv[1:]:
  for q in ("Call get_weather for Berlin and get_time for Berlin. Make both calls now.","What is the weather in Berlin, and what is the weather in Paris?"):
    b={"model":m,"stream":True,"messages":[{"role":"user","content":q}],"tools":[{"type":"function","function":{"name":n,"description":d,"parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}} for n,d in (("get_weather","Get the current weather for a city."),("get_time","Get the current time in a city."))]}
    L=urllib.request.urlopen(urllib.request.Request("http://sma961-ollama:11434/api/chat",json.dumps(b).encode())).read().decode().splitlines()
    print("==",m,q,len(L))
    for l in L:
      d=json.loads(l)["message"]; k=[x for x in("content","thinking","tool_calls") if d.get(x)]
      if len(k)>1 or d.get("tool_calls"): print("  ",k,json.dumps(d)[:400])
