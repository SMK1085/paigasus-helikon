import json,struct,sys,re
for path in sys.argv[1:]:
    raw=open(path,'rb').read(); print('==',path.split('/')[-2:],len(raw))
    if raw[:1]==b'{': print('  keys',sorted(json.loads(raw)),len(raw),'bytes'); continue
    at=0
    while at<len(raw):
        t,h=struct.unpack('>II',raw[at:at+8]); b=raw[at+12:at+12+h]
        k=re.search(rb':event-type\x07..([A-Za-z]+)',b,re.S).group(1).decode()
        p=json.loads(raw[at+12+h:at+t-4]); p.pop('p',None)
        s=re.sub(r'("signature": ")([^"]+)',lambda m:m[1]+f'<{len(m[2])} chars>',json.dumps(p,ensure_ascii=False))
        print('  ',k,s[:230]); at+=t
