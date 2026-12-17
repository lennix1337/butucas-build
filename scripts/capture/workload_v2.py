"""Offline workload receipt V2 validator. No game, GPU, writes to capture or repo.
Exit 0 only for complete selected-native submission/physical completion scope.
Exit 2 for incomplete/ambiguous evidence. JSON stdout. Not GPU invocation proof.
"""
import argparse
import bisect
import csv
import hashlib
import importlib.util
import json
import re
import sys
from pathlib import Path
from collections import Counter

MAX = (1 << 64) - 1
NAMES = ("draw", "indexed", "dispatch", "mesh", "indirect", "buffer", "texture",
         "pso", "root", "heaps", "vertex_view", "index_view", "root_constants",
         "root_view", "root_table")
DECL = ("copy", "fill", "refresh", "gpu_write", "texture", "plane", "placed",
        "bottom_write", "texture_back", "opaque_steps")
DIGEST = re.compile(r"[0-9a-f]{64}\Z")
def require(ok, why):
    if not ok:
        raise ValueError(why)

def nums(xs):
    require(all(re.fullmatch(r"[0-9]+", x) and len(x) <= 20 for x in xs), "invalid unsigned integer")
    a = tuple(map(int, xs))
    require(all(x <= MAX for x in a), "integer overflow")
    return a

def bracket(lo, hi):
    return 0 < lo <= hi < MAX

def frame_window(capture, frame_tool):
    # Recompute from original game.log and world boundary markers. Never
    # accept an arbitrary CSV with coverage_complete=True as evidence.
    for name in ("gameplay-start-ns", "gameplay-required-end-ns",
                 "gameplay-before-inspection-ns", "game.pid", "game.log"):
        require((capture / name).is_file(), "missing capture evidence: " + name)
    spec = importlib.util.spec_from_file_location("victory_frame_diagnose", frame_tool)
    require(spec is not None and spec.loader is not None, "frame_diagnose unavailable")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    data = mod.analyze(capture)
    summary = data["summary"]["gameplay_qpc"]
    require(summary["complete"] and summary["explicit_boundaries"],
            "unqualified gameplay: " + repr(summary.get("issues")))
    rows = data["gameplay_frames"]
    # If an existing CSV is supplied in the capture, require exact agreement.
    path = capture / "frame_diagnose" / "gameplay_frames.csv"
    fields = ("frame_index", "qpc_start_tick", "qpc_end_tick", "qpc_frequency_hz",
              "coverage_complete", "selection_method")
    if path.exists():
        with path.open(encoding="utf-8-sig", newline="") as f:
            saved = list(csv.DictReader(f))
        require(len(saved) == len(rows) and all(
            str(a[k]) == str(b[k]) for a,b in zip(saved,rows) for k in fields),
            "gameplay_frames.csv disagrees with source log")
    return int((capture / "game.pid").read_text(encoding="utf-8-sig").strip()), rows

def validate_frames(rows):
    require(bool(rows), "no world intervals")
    hz = int(rows[0]["qpc_frequency_hz"])
    require(hz > 0, "invalid frame frequency")
    starts, ends = [], []
    for i, row in enumerate(rows):
        a,b = int(row["qpc_start_tick"]), int(row["qpc_end_tick"])
        require(row["coverage_complete"] is True and row["selection_method"] == "qpc_utc_estimate"
                and int(row["qpc_frequency_hz"]) == hz and 0 < a < b,
                "unqualified frame")
        if i:
            require(a == ends[-1] and int(row["frame_index"]) == int(rows[i-1]["frame_index"])+1,
                    "nonconsecutive frame intervals")
        starts.append(a); ends.append(b)
    return hz, starts, ends

def parse(stream, pid=None, rows=None):
    # Per-group membership is streamed; retained fence state is bounded by
    # header caps. Repeated recording IDs deliberately remain occurrences.
    h = next(stream, "").split()
    require(len(h) == 15 and h[:2] == ["V","2"], "not exact workload schema V2")
    hp,hz,start,capg,capl = nums(h[2:7])
    require(hp > 0 and hz > 0 and start > 0 and 0 < capg <= 524288
            and 0 < capl <= 2097152, "invalid header")
    props = dict(x.split("=",1) for x in h[7:])
    async_mode = props.get("scope") == "title_selected_native_queue_engines"
    require(props == dict(scope=("title_selected_native_queue_engines" if async_mode else
                    "title_selected_native_direct_queue"), helpers="omitted", resources="unknown",
                    completion=("normal_host_direct_or_async_link_fences" if async_mode else "normal_host_direct_fence"),
                    binds="selected_native_only", copies="selected_native_only",
                    indirect="metadata_only", identity=props.get("identity"))
            and props["identity"] in ("0","1"), "unsupported header scope")
    if rows is not None:
        fhz, starts, ends = validate_frames(rows)
        require(hp == pid and hz == fhz and start <= starts[0], "PID/QPC/window mismatch")
        lo,hi = starts[0],ends[-1]
    else:
        lo=hi=None; ends=[]
    pending = None
    seq=ng=nl=last_end=last_fence=0
    fs = {}
    selected = Counter()
    selected_frames = Counter()
    counts = [0]*54
    unknown = 0
    digest = hashlib.sha256()
    cut = None
    gaps=[]
    stopped=False
    tail=False
    proofs=Counter()
    # Link-order tokens are shared among K and R; conflicting reuse is invalid.
    links=[{},{}]
    def link_token(e, v,a,b,p,ph):
        require(0 < v < MAX and v > p and bracket(a,b) and
                (p==0)==(ph==0) and a>=ph, "invalid link token")
        token=(a,b,p,ph)
        require(v not in links[e] or links[e][v]==token, "conflicting link token")
        links[e][v]=token
    def add_proof(f,key,value):
        require(f in fs and key not in fs[f], "unknown/duplicate fence proof "+key)
        fs[f][key]=value
        proofs[key]+=1
    for lineno,line in enumerate(stream,2):
        require(len(line)<=4096, "overlong row")
        if not line.endswith("\n"):
            tail=True; break
        t=line.split()
        require(bool(t) and not stopped, "record after STOP or empty row")
        k=t[0]
        if pending is not None:
            require(k in ("L","E"), "interrupted G/L/E group")
        if k=="G":
            require(cut is None and len(t)==(8 if async_mode else 7), "bad G/CUT")
            s,a,b,f,n,bad,*d=nums(t[1:])
            domain=d[0] if d else 0
            require(s==seq+1 and a>=start and a>=last_end and bracket(a,b)
                    and 0<f<MAX and f>=last_fence and n<=4096 and bad in (0,1)
                    and domain in (0,1,2), "invalid G")
            state=fs.setdefault(f,{"end":0,"domains":set(),"engine":[0,0],"selected":0})
            require(not any(x in state for x in ("D","S","C","K","U","R","O"))
                    and (not state["domains"] or (0 in state["domains"])==(domain==0)),
                    "group after proof or mixed host domain")
            state["end"]=b; state["domains"].add(domain)
            if domain: state["engine"][domain-1]=b
            seq=s; ng+=1; last_end=b; last_fence=f
            require(seq<=capg,"group cap exceeded")
            # End-tick attribution is CPU submission, not GPU execution.
            in_window=lo is not None and a<=hi and b>lo
            if in_window:
                require(a>=lo and b<=hi,"group straddles integral window boundary")
            pending=[s,a,b,f,n,bad,domain,0,in_window]
        elif k=="L":
            require(pending is not None and len(t)==61, "invalid L shape")
            s,rid=nums(t[1:3])
            require(s==pending[0] and rid>0 and all(DIGEST.fullmatch(x) for x in t[3:5]),"bad L identity")
            u,bad,*v=nums(t[5:])
            require(bad in (0,1) and len(v)==54,"bad L values")
            pending[7]+=1; nl+=1
            require(nl<=capl and pending[7]<=pending[4],"list cap/multiplicity exceeded")
            if pending[8]:
                require(not bad,"bad selected L")
                unknown |= u
                for i,x in enumerate(v): counts[i]+=x
                # Recording IDs are process-local. Digest retains occurrence
                # order and selected command/aux digests, not resource content.
                digest.update((" ".join(t[3:])+"\n").encode("ascii"))
        elif k=="E":
            require(pending is not None and len(t)==5,"invalid E")
            s,title,other,null=nums(t[1:])
            ps,a,b,f,n,bad,d,seen,inside=pending
            require(s==ps and title==seen and title+other+null==n,"G/L/E multiplicity mismatch")
            if inside:
                require(not bad and not null,"bad/null selected native group")
                fs[f]["selected"]+=1
                selected["groups"]+=1; selected["lists"]+=title
                selected["other_native_slots"]+=other
                selected["domain_"+str(d)]+=1
                idx=bisect.bisect_left(ends,b)
                selected_frames[idx]+=1
                if a < (lo if idx==0 else ends[idx-1]):
                    selected["cross_frame_groups"]+=1
            pending=None
        elif k=="CUT":
            require(cut is None and len(t)==(8 if async_mode else 7),"bad CUT")
            g,l,a,b,f=nums(t[1:6])
            require(g==seq and l==nl and bracket(a,b),"CUT counts/order")
            if async_mode: require(nums(t[7:]) [0] in (0,1,2,255),"CUT domain")
            cut=(a,b,f,t[6])
        elif k=="X":
            require(cut is None and len(t)==5,"bad X")
            s,a,f=nums(t[1:4]); require(s==seq+1 and s<=capg,"gap sequence")
            seq=s; gaps.append((a,f,t[4]))
        elif k=="Y":
            require(cut is not None and len(t)==4,"bad Y")
            a,f=nums(t[1:3]); gaps.append((a,f,t[3]))
        elif k=="STOP":
            require(len(t)==4 and nums(t[1:3])==(seq,nl),"bad STOP")
            stopped=True
        elif k=="D":
            require(async_mode and len(t)==3,"bad D")
            f,a=nums(t[1:]); add_proof(f,k,a)
        elif k=="S":
            require(len(t)==4,"bad S")
            d,f,a=nums(t[1:]); require(d==1,"bad S domain"); add_proof(f,k,a)
        elif k=="C":
            require(len(t)==6,"bad C")
            d,f,c,a=nums(t[1:5]); require(d==1,"bad C domain"); add_proof(f,k,(c,a))
        elif k=="K":
            require(async_mode and len(t)==7,"bad K")
            f,v,a,b,p,ph=nums(t[1:]); link_token(0,v,a,b,p,ph); add_proof(f,k,(v,a,b))
        elif k=="U":
            require(async_mode and len(t)==5,"bad U")
            f,v,c,a=nums(t[1:]); add_proof(f,k,(v,c,a))
        elif k=="R":
            require(async_mode and len(t)==22,"bad R")
            f,mask,*v=nums(t[1:])
            require(1<=mask<=3,"bad R mask")
            for e in range(2):
                l,a,b,p,ph,wa,wb=v[7*e:7*e+7]
                if mask & (1<<e):
                    link_token(e,l,a,b,p,ph)
                else: require(not any(v[7*e:7*e+7]),"unused R engine nonzero")
            add_proof(f,k,(mask,v))
        elif k=="O":
            require(async_mode and len(t)==6,"bad O")
            f,c,d,a=nums(t[1:5]); add_proof(f,k,(c,d,a))
        else:
            raise ValueError("unsupported row: "+k)
    require(pending is None and not tail,"truncated group/row")
    # Verify known predecessor tokens when present; skipped signals may not
    # have a published receipt, so do not demand a full signal chain.
    for domain in links:
        for v,(a,b,p,ph) in domain.items():
            require(p not in domain or domain[p][1]==ph,"link predecessor mismatch")
    for f,p in fs.items():
        end=p["end"]; domains=p["domains"]
        if "D" in p:
            require(domains in ({0},{1}) and end<=p["D"]<MAX and "R" not in p,
                    "contradictory D")
        if "S" in p:
            require(domains=={0} and end<=p["S"]<MAX,"contradictory S")
        if "C" in p:
            c,a=p["C"]
            require(domains=={0} and f<=c<MAX and end<=a<MAX,"contradictory C")
        if "K" in p:
            v,a,b=p["K"]
            require("D" in p and p["D"]<a and "R" not in p,"contradictory K")
        if "U" in p:
            v,c,a=p["U"]
            require("K" in p and p["K"][0]==v and p["K"][2]<=a<MAX and v<=c<MAX,
                    "contradictory U")
        if "R" in p:
            require(domains <= {1,2} and not any(x in p for x in ("D","S","C","K","U")),
                    "contradictory R")
        if "O" in p:
            require("R" in p,"O without R")
    out=dict(pid=hp,qpc_hz=hz,groups=ng,lists=nl,gaps=len(gaps),cut=cut,stopped=stopped,
             proof_rows=dict(proofs),selected=dict(selected),qualified=False,
             scope=props,limitations=["selected native only; helpers and resources omitted/unknown",
              "indirect quantities are metadata, not physical invocations",
              "declared/deferred quantities are not actual traffic; CPU quantities have emitter-defined semantics",
              "QPC group end assigns CPU submission, never GPU execution or scanout"])
    if rows is None:
        out["reason"]="no verified gameplay window"
        return out
    require(not stopped,"STOP invalidates integral certificate")
    require(props["identity"]=="1","PSO identity recording not enabled")
    # A following admitted group or first CUT proves the receipt continued
    # beyond the final interval. A last G before it alone is not a watermark.
    require(last_end>hi or (cut is not None and cut[0]>hi),"receipt ends before final gameplay boundary")
    require(cut is None or (cut[0]>hi and not fs.get(cut[2],{}).get("selected")),
            "CUT intersects gameplay or selected fence")
    require(selected["groups"]>0,"no selected groups")
    # A long frame can have no native submissions, e.g. while waiting. A
    # later admitted group (or CUT), continuous sequence and no unproven
    # gaps certify the observation window, not a minimum work count per frame.
    # The emitter deduplicates this domain warning globally; never rely on
    # normal S/C in an async-ambiguous capture. Independent K/U/R/O can prove.
    ambiguous=any(r=="async-host-fence-ambiguous" for _,_,r in gaps)
    require(all(r=="async-host-fence-ambiguous" and async_mode for _,_,r in gaps),
            "gap invalidates integral certificate: "+repr(gaps[:8]))
    completed=Counter()
    for f,p in fs.items():
        if not p["selected"]: continue
        end=p["end"]; domains=p["domains"]
        method=None
        if domains=={0} and not ambiguous and "S" in p and "C" in p:
            c,a=p["C"]
            if end<=p["S"]<MAX and f<=c<MAX and end<=a<MAX:
                method="normal_direct"
        if method is None and domains in ({0},{1}) and all(k in p for k in ("D","K","U")):
            v,a,b=p["K"]; uv,c,at=p["U"]
            if end<=p["D"]<a<=b<=at<MAX and uv==v and v<=c<MAX:
                method="direct_link"
        if method is None and domains <= {1,2} and "R" in p and "O" in p:
            mask,v=p["R"]; c,d,at=p["O"]; hv,ha,hb,sa,sb=v[14:]
            valid=mask & sum(1<<(e-1) for e in domains)==sum(1<<(e-1) for e in domains)
            valid &= bracket(sa,sb) and end<=sa and sb<=at<MAX
            valid &= (ha==hb==0 if hv==0 else 0<hv<f and bracket(ha,hb) and hb<=sa)
            for e,obs in enumerate((c,d)):
                link,a,b,prev,ph,wa,wb=v[e*7:e*7+7]
                if mask & (1<<e):
                    valid &= p["engine"][e]<=a and bracket(wa,wb) and b<=wa<=wb<=sa and link<=obs<MAX
                else: valid &= obs==0
            if valid: method="async_links"
        require(method is not None,"no physical completion for selected fence "+str(f))
        completed[method]+=p["selected"]
    out.update(qualified=True, intervals=len(ends), covered_intervals=len(ends),
               intervals_with_selected_groups=len(selected_frames),
               intervals_without_selected_groups=len(ends)-len(selected_frames),
               completion_groups=dict(completed), unknown_mask=unknown,
               selected_counts=dict(zip(NAMES,counts[:15])),
               selected_quantities=dict(zip(NAMES,counts[15:30])),
               declared_quantities=dict(zip(DECL,counts[30:40])),
               cpu_occurrence_pairs=[counts[i:i+2] for i in range(40,54,2)],
               ordered_selected_occurrence_digest=digest.hexdigest(),
               window_qpc=[lo,hi])
    return out

def main():
    a=argparse.ArgumentParser(description=__doc__)
    a.add_argument("receipt",type=Path); a.add_argument("capture",type=Path)
    a.add_argument("--frame-tool",type=Path,default=Path(__file__).with_name("frame_diagnose.py"))
    args=a.parse_args()
    try:
        try: pid,rows=frame_window(args.capture,args.frame_tool)
        except (OSError,ValueError,KeyError,TypeError) as e:
            with args.receipt.open(encoding="ascii",newline="") as f: out=parse(f)
            out["reason"]=str(e)
        else:
            with args.receipt.open(encoding="ascii",newline="") as f: out=parse(f,pid,rows)
    except (OSError,ValueError,KeyError,TypeError) as e:
        out={"qualified":False,"reason":str(e)}
    print(json.dumps(out,indent=2))
    return 0 if out["qualified"] else 2

if __name__=="__main__":
    sys.exit(main())
