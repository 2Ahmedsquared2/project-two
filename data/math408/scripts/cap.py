#!/usr/bin/env python3
"""MATH408 per-block capture: node write time vs public WS arrival. stdlib only.
usage: cap.py NAME MINUTES MODE PEER OUTDIR   (MODE batched|streaming)
Node arm: tails ~/hl/data/node_fills_by_block/hourly/<date>/<hour> (written per block).
WS arm: wss://api.hyperliquid.xyz/ws trades for every coin; join by fill tid.
All stamps are CLOCK_REALTIME ns on this host (one clock). lead_ms = ws_first - node_first (+ = node earlier)."""
import sys,os,ssl,socket,json,time,threading,base64,struct,glob,subprocess,csv,urllib.request,datetime
name,minutes,mode,peer,outdir=sys.argv[1],float(sys.argv[2]),sys.argv[3],sys.argv[4],sys.argv[5]
os.makedirs(outdir,exist_ok=True)
HOME=os.path.expanduser("~"); BASE=HOME+"/hl/data/node_fills_by_block/hourly"
stop=threading.Event(); T0=time.time_ns()
node={}   # height -> dict
ws_tid={} # tid -> recv_ns (first)
stats={"ws_frames":0,"ws_trades":0,"node_lines":0,"ws_reconnects":0}
def chrony():
    try:
        o=subprocess.run(["chronyc","tracking"],capture_output=True,text=True,timeout=5).stdout
        d={l.split(":")[0].strip():l.split(":",1)[1].strip() for l in o.splitlines() if ":" in l}
        return {"t_ns":time.time_ns(),"system_time":d.get("System time"),"last_offset":d.get("Last offset"),"rms":d.get("RMS offset"),"ref":d.get("Reference ID")}
    except Exception as e: return {"t_ns":time.time_ns(),"err":str(e)}
chrony_log=[chrony()]
def chrony_loop():
    while not stop.wait(60): chrony_log.append(chrony())
def newest():
    fs=glob.glob(BASE+"/*/*"); 
    return max(fs,key=lambda p:(os.path.basename(os.path.dirname(p)),int(os.path.basename(p)))) if fs else None
def parse_ms(s):
    s=s.rstrip("Z"); 
    if "." in s: a,b=s.split("."); s=a+"."+(b+"000000")[:6]
    else: s+=".000000"
    return int(datetime.datetime.strptime(s,"%Y-%m-%dT%H:%M:%S.%f").replace(tzinfo=datetime.timezone.utc).timestamp()*1000+0.5) if False else int(round(datetime.datetime.strptime(s,"%Y-%m-%dT%H:%M:%S.%f").replace(tzinfo=datetime.timezone.utc).timestamp()*1e6))/1000.0
def node_loop():
    cur=None;f=None;buf=b""
    while not stop.is_set():
        p=newest()
        if p!=cur and p:
            if f: # drain old file first
                while True:
                    ch=f.read(1<<20)
                    if not ch: break
                    buf+=ch
                    handle(buf); buf=buf.rsplit(b"\n",1)[-1] if b"\n" in buf else buf
                f.close()
            f=open(p,"rb"); f.seek(0,2) if cur is None else None; cur=p; buf=b""
        if not f: time.sleep(0.05); continue
        ch=f.read(1<<20)
        if not ch: time.sleep(0.0005); continue
        t=time.time_ns()
        buf+=ch
        if b"\n" in buf:
            parts=buf.split(b"\n"); buf=parts.pop()
            for ln in parts: rec(ln,t)
def handle(b):
    parts=b.split(b"\n")
    for ln in parts[:-1]: rec(ln,time.time_ns())
def rec(ln,t):
    if not ln.strip(): return
    try: j=json.loads(ln)
    except Exception: return
    h=j.get("block_number"); 
    if h is None: return
    stats["node_lines"]+=1
    n=node.get(h)
    if n is None:
        n=node[h]={"h":h,"block_time":j.get("block_time"),"local_time":j.get("local_time"),"recv_ns":t,"tids":set(),"lines":0}
    n["lines"]+=1
    for ev in j.get("events",[]):
        try: n["tids"].add(ev[1]["tid"])
        except Exception: pass
# --- minimal ws client
def ws_connect():
    ctx=ssl.create_default_context(); s=socket.create_connection(("api.hyperliquid.xyz",443),timeout=10)
    s=ctx.wrap_socket(s,server_hostname="api.hyperliquid.xyz")
    k=base64.b64encode(os.urandom(16)).decode()
    s.sendall(("GET /ws HTTP/1.1\r\nHost: api.hyperliquid.xyz\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\n\r\n"%k).encode())
    r=b""
    while b"\r\n\r\n" not in r: r+=s.recv(4096)
    head,rest=r.split(b"\r\n\r\n",1); assert b" 101 " in head.split(b"\r\n")[0],head
    s.settimeout(5); return s,rest
def ws_send(s,txt):
    d=txt.encode(); m=os.urandom(4); n=len(d)
    h=b"\x81"+(bytes([0x80|n]) if n<126 else b"\xfe"+struct.pack(">H",n))+m
    s.sendall(h+bytes(b^m[i%4] for i,b in enumerate(d)))
def ws_loop(coins):
    while not stop.is_set():
        try:
            s,buf=ws_connect()
            for c in coins: ws_send(s,json.dumps({"method":"subscribe","subscription":{"type":"trades","coin":c}}))
            sub_t=time.time_ns(); msg=b""; T=sub_t
            while not stop.is_set():
                while True:
                    if len(buf)>=2:
                        op=buf[0]&15; ln=buf[1]&127; o=2
                        if ln==126:
                            if len(buf)<4: break
                            ln=struct.unpack(">H",buf[2:4])[0];o=4
                        elif ln==127:
                            if len(buf)<10: break
                            ln=struct.unpack(">Q",buf[2:10])[0];o=10
                        if len(buf)<o+ln: break
                        pl=buf[o:o+ln]; buf=buf[o+ln:]
                        if op in(1,0): msg+=pl
                        if op==9: pass
                        if (op in(1,0)) and (True):
                            fin=True
                            try: proc(msg,T);msg=b""
                            except NameError: pass
                    else: break
                try: ch=s.recv(1<<16)
                except socket.timeout:
                    ws_send(s,'{"method":"ping"}'); continue
                if not ch: raise EOFError
                T=time.time_ns(); buf+=ch
        except Exception as e:
            stats["ws_reconnects"]+=1; sys.stderr.write("ws err %r\n"%(e,)) if stats["ws_reconnects"]<3 else None; time.sleep(1)
def proc(m,t):
    try: j=json.loads(m)
    except Exception: return
    if j.get("channel")!="trades": return
    stats["ws_frames"]+=1
    d=j.get("data") or []
    if isinstance(d,dict): d=d.get("trades",[])
    for tr in d:
        if tr.get("isSnapshot"): continue
        if tr.get("time",0) < T0/1e6-5000: continue
        stats["ws_trades"]+=1
        ws_tid.setdefault(tr["tid"],t)
def main():
    meta=json.load(urllib.request.urlopen(urllib.request.Request("https://api.hyperliquid.xyz/info",json.dumps({"type":"meta"}).encode(),{"Content-Type":"application/json"}),timeout=10))
    coins=[u["name"] for u in meta["universe"]]
    for th in (threading.Thread(target=node_loop,daemon=True),threading.Thread(target=ws_loop,args=(coins,),daemon=True),threading.Thread(target=chrony_loop,daemon=True)): th.start()
    time.sleep(minutes*60); stop.set(); time.sleep(1.5); chrony_log.append(chrony())
    rows=[]
    for h in sorted(node):
        n=node[h]; ws=[ws_tid[t] for t in n["tids"] if t in ws_tid]; w=min(ws) if ws else None
        lt=n["local_time"]; 
        try: lt_ns=int(round(parse_ms(lt)*1e6)) if lt else None
        except Exception: lt_ns=None
        bt=None
        try: bt=parse_ms(n["block_time"])
        except Exception: pass
        rows.append([h,n["block_time"],bt,n["local_time"],lt_ns,n["recv_ns"],w,
          None if w is None else round((w-n["recv_ns"])/1e6,3),
          None if (w is None or lt_ns is None) else round((w-lt_ns)/1e6,3),
          len(n["tids"]),len(ws),n["lines"],peer,mode,name])
    with open(outdir+"/%s.csv"%name,"w",newline="") as f:
        w=csv.writer(f); w.writerow("height,block_time,block_time_ms,node_local_time,node_local_time_ns,node_recv_ns,ws_first_recv_ns,lead_ms_vs_recv,lead_ms_vs_node_local_time,n_tids,n_tids_seen_on_ws,node_lines,peer,mode,run".split(",")); w.writerows(rows)
    json.dump({"run":name,"mode":mode,"peer":peer,"minutes":minutes,"start_ns":T0,"end_ns":time.time_ns(),"stats":stats,"blocks":len(rows),"blocks_with_ws":sum(1 for r in rows if r[6]),"chrony":chrony_log},open(outdir+"/%s.meta.json"%name,"w"))
    print(json.dumps({"run":name,"blocks":len(rows),"with_ws":sum(1 for r in rows if r[6]),**stats}))
main()
