#!/usr/bin/env python3
"""MATH408 analysis. Reads data/math408/runs, writes per_minute_lead.csv, apply_series.csv, summary.csv, summary.md.
lead_ms = lead_ms_vs_recv (public WS first arrival - node block-file arrival; + = node first).
For batched runs also lead_ms_vs_node_local_time (node write stamp), which avoids file-buffering artefacts."""
import pandas as pd, numpy as np, json, re, glob, os
D=os.path.join(os.path.dirname(__file__),"..","runs"); O=os.path.join(os.path.dirname(__file__),"..")
def q(s,p): return float(np.percentile(s,p)) if len(s) else np.nan
notes={}
for f in sorted(glob.glob(D+"/*.notes.txt")):
    r=os.path.basename(f).split(".")[0]; t=open(f).read()
    if r=="smoke": continue  # 1-min plumbing test, no coins file
    g=lambda k:(re.search(k+r"=(\S+)",t) or [None,None])[1]
    mode=g("mode"); failed="FAILED" in t
    inst=g("instance_type"); 
    notes[r]=dict(run=r,instance_type=inst or "m8i.4xlarge (assumed, not stamped)",affinity=g("affinity") or "unstamped(off)",
        mode=mode or "n/a",failed=failed,fail_reason=(re.search(r"FAILED: ([^;]*)",t) or [None,""])[1].strip() if failed else "")
for f in glob.glob(D+"/run*_apply.csv"):  # run10_E: apply only
    r=os.path.basename(f).split("_apply")[0]; notes.setdefault(r,dict(run=r,instance_type="?",affinity="?",mode="n/a",failed=True,fail_reason=""))
pm=[];ap=[];rows=[];cor=[]
for r in sorted(notes):
    n=notes[r]; fm=f"{D}/{r}.csv"
    row=dict(setup=None,**n,blocks=0,blocks_with_ws=0,btc_n=0,btc_method="")
    if os.path.exists(fm) and not n["failed"]:
        m=json.load(open(f"{D}/{r}.meta.json")); st=m["start_ns"]
        d=pd.read_csv(fm); d["min"]=((d.node_recv_ns-st)//60_000_000_000).astype(int)
        c=pd.read_csv(f"{D}/{r}_coins.csv"); b=c[c.coin=="BTC"]
        hb=set(b.height)
        if b.lead_ms_vs_coin_recv.notna().any():
            bt=b.dropna(subset=["lead_ms_vs_coin_recv"]).assign(lead=lambda x:x.lead_ms_vs_coin_recv); meth="coin-level lead (coins file)"
            bt=bt.merge(d[["height","min"]],on="height",how="left")
        else:
            bt=d[d.height.isin(hb)].dropna(subset=["lead_ms_vs_recv"]).assign(lead=lambda x:x.lead_ms_vs_recv); meth="APPROX: block lead joined on height (coins file has no lead)"
        w=d.dropna(subset=["lead_ms_vs_recv"]).copy(); w["lead"]=w.lead_ms_vs_recv
        for tag,x in (("all",w),("BTC",bt)):
            for k,g in x.groupby("min"):
                pm.append(dict(run=r,minute=k,coins=tag,n=len(g),p10=q(g.lead,10),p50=q(g.lead,50),p90=q(g.lead,90),btc_method=meth if tag=="BTC" else ""))
        nl=w.lead_ms_vs_node_local_time.dropna()
        for tag,x in (("all",w.lead),("BTC",bt.lead)):
            row.update({f"{tag}_n":len(x),f"{tag}_node_first_pct":100*(x>0).mean() if len(x) else np.nan,
              **{f"{tag}_p{p}":q(x,p) for p in (10,50,90,99)}})
        row.update(blocks=len(d),blocks_with_ws=len(w),btc_n=len(bt),btc_method=meth,
            all_p50_vs_node_write=q(nl,50) if n["mode"]=="batched" else np.nan)
        # apply
        fa=f"{D}/{r}_apply.csv"
        if os.path.exists(fa):
            a=pd.read_csv(fa); a=a[(a.epoch_s*1e9>=st)&(a.epoch_s*1e9<=m["end_ns"])]
            a["minute"]=((a.epoch_s*1e9-st)//60e9).astype(int)
            ap.append(a[["run","phase","mode","minute","epoch_s","feed_age_s","blocks_per_s_10s","blocks_per_s_2m","chain_blocks_per_s_2m"]])
            a["ratio"]=a.blocks_per_s_2m/a.chain_blocks_per_s_2m
            mm=a.groupby("minute").agg(apply10=("blocks_per_s_10s","mean"),ratio=("ratio","mean"),feed=("feed_age_s","mean"))
            j=mm.join(w.groupby("min").lead.median().rename("lead50"),how="inner").dropna()
            cor.append(dict(run=r,minutes=len(j),corr_lead_vs_apply10=j.lead50.corr(j.apply10) if len(j)>2 else np.nan,
              corr_lead_vs_apply_over_chain=j.lead50.corr(j.ratio) if len(j)>2 else np.nan,corr_lead_vs_feed_age=j.lead50.corr(j.feed) if len(j)>2 else np.nan,
              median_chain_bps=a.chain_blocks_per_s_2m.median(),median_apply_bps_2m=a.blocks_per_s_2m.median()))
    rows.append(row)
pd.DataFrame(pm).to_csv(O+"/per_minute_lead.csv",index=False,float_format="%.2f")
pd.concat(ap).to_csv(O+"/apply_series.csv",index=False)
pd.DataFrame(cor).to_csv(O+"/apply_lead_correlation.csv",index=False,float_format="%.3f")
S=pd.DataFrame(rows); S["setup"]=S["mode"]+"/"+S["affinity"]
S.to_csv(O+"/summary_by_run.csv",index=False,float_format="%.2f")
# aggregate setup x instance (pooled blocks across successful runs)
agg=[]
ok=S[~S.failed]
for (su,it),g in S.groupby(["setup","instance_type"]):
    gg=g[~g.failed]; rec=dict(setup=su,instance_type=it,runs_ok=len(gg),runs_failed=int(g.failed.sum()),failed_runs=",".join(g[g.failed].run))
    for tag in ("all","BTC"):
        pool=[]
        for r in gg.run:
            d=pd.read_csv(f"{D}/{r}.csv").dropna(subset=["lead_ms_vs_recv"])
            if tag=="all": pool.append(d.lead_ms_vs_recv)
            else:
                c=pd.read_csv(f"{D}/{r}_coins.csv"); b=c[c.coin=="BTC"]
                x=b.lead_ms_vs_coin_recv.dropna() if b.lead_ms_vs_coin_recv.notna().any() else d[d.height.isin(set(b.height))].lead_ms_vs_recv
                pool.append(x)
        x=pd.concat(pool) if pool else pd.Series(dtype=float)
        rec.update({f"{tag}_n":len(x),f"{tag}_node_first_pct":100*(x>0).mean() if len(x) else np.nan,**{f"{tag}_p{p}":q(x,p) for p in (10,50,90,99)}})
    rec["blocks"]=int(gg.blocks.sum()); agg.append(rec)
A=pd.DataFrame(agg); A.to_csv(O+"/summary.csv",index=False,float_format="%.1f")
def md(df,cols):
    return "\n".join(["|"+"|".join(cols)+"|","|"+"|".join("---" for _ in cols)+"|"]+["|"+"|".join("" if pd.isna(v) else (f"{v:.1f}" if isinstance(v,float) else str(v)) for v in r)+"|" for r in df[cols].itertuples(index=False)])
t="# Summary (lead_ms_vs_recv; + = node first; n = blocks with a matching public-WS trade)\n\n## Pooled by setup x instance\n\n"+md(A,["setup","instance_type","runs_ok","runs_failed","failed_runs","blocks","all_n","all_node_first_pct","all_p10","all_p50","all_p90","all_p99","BTC_n","BTC_node_first_pct","BTC_p10","BTC_p50","BTC_p90","BTC_p99"])
t+="\n\n## Per run (failed runs included)\n\n"+md(S.fillna({"fail_reason":""}),["run","setup","instance_type","failed","fail_reason","blocks","all_n","all_node_first_pct","all_p10","all_p50","all_p90","all_p99","all_p50_vs_node_write","BTC_n","BTC_p50","btc_method"])
t+="\n\n## Lead vs apply rate (per minute, within capture window)\n\n"+md(pd.DataFrame(cor),list(cor[0].keys()))+"\n"
open(O+"/summary.md","w").write(t); print(t)
