from pathlib import Path
import subprocess,json,shutil,sys
w=Path(__file__).parent
name=sys.argv[1]
build=['cargo','build','--release','--locked','--bin','tcpudp-http-tunnel']
subprocess.run(build,check=True)
(w/name).mkdir(exist_ok=True)
shutil.copy2('target/release/tcpudp-http-tunnel',w/name/'tcpudp-http-tunnel')
shutil.copy2('src/webtransport.rs',w/(name+'.rs'))
shutil.copy2('Cargo.toml',w/(name+'.Cargo.toml'))
cmd=[str(w/'perf-baseline'),'--binary-dir',str(w/name),'--tunnel-protocol','webtransport','--modes','https2','--workers','4','--workloads','download,mixed','--parallel','32','--duration-ms','5000','--repeats','2','--label',name,'--output',str(w/(name+'.csv'))]+sys.argv[2:]
(w/(name+'-command.json')).write_text(json.dumps(cmd,indent=2))
raise SystemExit(subprocess.call(cmd))
