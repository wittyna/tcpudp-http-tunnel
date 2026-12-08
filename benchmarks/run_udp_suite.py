"""Release UDP measurements using the compiled CLI pair, with direct UDP controls."""
import argparse,hashlib,json,subprocess,platform
from pathlib import Path
from datetime import datetime
from zoneinfo import ZoneInfo
from run_support import current_binary
ROOT=Path(__file__).resolve().parents[1]
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
def main():
 p=argparse.ArgumentParser();p.add_argument('--prefix',required=True);a=p.parse_args();out=ROOT/'benchmarks/pilots'
 assert not list(out.glob(a.prefix+'-*')), 'Choose an unused prefix'
 driver=ROOT/'target/release/examples/udp_perf';binary=ROOT/'target/release/tcpudp-http-tunnel';nginx=ROOT/'benchmarks/tools/nginx-1.28.0/objs/nginx'
 current_binary(binary)
 scenarios=[('direct-64','direct',64,1,10000,False,False),('direct-1200','direct',1200,1,10000,False,False),('direct-load','direct',1200,8,80000,False,False),('ws','ws',1200,1,10000,False,False),('wss-64','wss',64,1,10000,False,False),('wss','wss',1200,1,10000,False,False),('http1','http1',1200,1,10000,False,False),('http2','http2',1200,1,10000,False,False),('https1','https1',1200,1,10000,False,False),('https2','https2',1200,1,10000,False,False),('nginx-wss','wss',1200,1,10000,True,False),('nginx-https1','https1',1200,1,10000,True,False),('nginx-https2','https2',1200,1,10000,True,False),('reverse-wss','wss',1200,1,10000,False,True),('nginx-reverse-wss','wss',1200,1,10000,True,True),('wss-load','wss',1200,8,80000,False,False),('nginx-wss-load','wss',1200,8,80000,True,False)]
 m={'date':datetime.now(ZoneInfo('Asia/Shanghai')).isoformat(),'platform':platform.platform(),'driver_sha256':sha(driver),'binary_sha256':sha(binary),'nginx_sha256':sha(nginx),'sources':{str(p.relative_to(ROOT)):sha(p)for p in (ROOT/'src').rglob('*.rs')},'runs':[]}
 for repeat in range(3):
  for name,mode,size,parallel,rate,proxy,reverse in (scenarios if repeat%2==0 else list(reversed(scenarios))):
   record=out/f'{a.prefix}-{name}-{repeat}.json';log=record.with_suffix('.log')
   cmd=[str(driver),'--binary',str(binary),'--mode',mode,'--size',str(size),'--parallel',str(parallel),'--rate',str(rate),'--duration-ms','2000','--output',str(record)]
   if proxy:cmd+=['--nginx',str(nginx)]
   if reverse:cmd+=['--reverse']
   print(name,repeat+1,flush=True)
   with log.open('w')as f:
    f.write('Command: '+' '.join(cmd)+'\n');f.flush();subprocess.run(cmd,cwd=ROOT,stdout=f,stderr=subprocess.STDOUT,check=True,timeout=45)
   m['runs'].append({'scenario':name,'round':repeat,'result':record.name,'sha256':sha(record),'log':log.name,'log_sha256':sha(log)})
   (out/f'{a.prefix}-manifest.json').write_text(json.dumps(m,indent=2)+'\n')
 print('PASS: all 51 release UDP measurements completed',flush=True)
if __name__=='__main__':main()
