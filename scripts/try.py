import json, sys, time, urllib.error, urllib.request

lang, path = sys.argv[1], sys.argv[2]
body = json.dumps({"language": lang, "files": [{"content": open(path).read()}]}).encode()
req = urllib.request.Request("http://localhost:2000/api/v2/execute", body,
                             {"content-type": "application/json"})
start = time.time()
try:
    res = json.load(urllib.request.urlopen(req))
except urllib.error.HTTPError as e:
    sys.exit(f"{e.code} {e.read().decode()}")
print(f"{time.time() - start:.1f}s")
for stage in ("compile", "run"):
    r = res.get(stage)
    if r:
        print(f"--- {stage}: code={r['code']} signal={r['signal']}\n{r['output']}")
