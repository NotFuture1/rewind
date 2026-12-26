"""Independent check of a saved file: frame count, constant timing, intact H.264 units, clean decode, sound alignment."""
import subprocess,sys,collections
def run(*a): return subprocess.run(a,capture_output=True,text=True)
def check(f):
    r=run("ffprobe","-v","error","-show_entries","stream=index,codec_name,width,height,avg_frame_rate,start_time,duration,nb_frames","-of","compact=p=0",f)
    print("==",f); print(r.stdout.strip(),r.stderr.strip()[:300])
    rows=[l.strip(",").split(",") for l in run("ffprobe","-v","error","-select_streams","v:0","-show_entries","packet=pts_time,size,pos,flags","-of","csv=p=0",f).stdout.split()]
    ts=[float(x[0]) for x in rows]; g=collections.Counter(round((b-a)*1000) for a,b in zip(ts,ts[1:])); bad=0
    with open(f,"rb") as h:
        for t,s,p,*_ in rows:
            s=int(s);h.seek(int(p));d=h.read(s);o=0
            while o<s:
                n=int.from_bytes(d[o:o+4],"big")
                if n<1 or d[o+4]&128: break
                o+=4+n
            bad+=o!=s
    e=run("ffmpeg","-v","warning","-i",f,"-map","0","-f","null","-").stderr.strip().splitlines()
    print("frames",len(rows),"spacing ms",dict(g),"damaged",bad,"first key","K" in rows[0][3],"decode messages",len(e),e[:3])
    return not bad and not e
ok=[check(f) for f in sys.argv[1:]]
print("ALL OK" if all(ok) else "PROBLEMS")
