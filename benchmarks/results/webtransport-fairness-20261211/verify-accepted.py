from pathlib import Path
import subprocess,json,time,hashlib
w=Path(__file__).parent
manifest=[]
suite=[]
for repeat in range(3):
    for variant in (['baseline','active16'] if repeat%2==0 else ['active16','baseline']):
        suite.append((f'normal-{variant}-{repeat}',variant, ['--workloads','latency,download,duplex,mixed,slowreader','--parallel','32','--duration-ms','5000','--samples','200']))
for scenario,extra in [('128',['--workloads','mixed','--parallel','128','--duration-ms','3000']),('wan200',['--workloads','download,mixed','--parallel','8','--duration-ms','3000','--rtt-ms','200','--bandwidth-mbps','100']),('reverse',['--workloads','mixed','--parallel','32','--duration-ms','5000','--reverse'])]:
    for variant in ['baseline','active16']:
        suite.append((f'{scenario}-{variant}',variant,extra))
for label,variant,extra in suite:
    label='accepted-'+label
    command=[str(w/'perf-baseline'),'--binary-dir',str(w/variant),'--tunnel-protocol','webtransport','--modes','https2','--workers','4','--repeats','1','--label',label,'--output',str(w/(label+'.csv'))]+extra
    started=time.time()
    record={'label':label,'command':command,'started_unix':started,'binary_sha256':hashlib.sha256((w/variant/'tcpudp-http-tunnel').read_bytes()).hexdigest()}
    manifest.append(record)
    (w/'accepted-verification-commands.json').write_text(json.dumps(manifest,indent=2))
    print('START',label,flush=True)
    with (w/(label+'.log')).open('w') as log:
        try:
            result=subprocess.run(command,stdout=log,stderr=subprocess.STDOUT,timeout=100)
            record['returncode']=result.returncode
        except subprocess.TimeoutExpired:
            record['returncode']='timeout'
    record['elapsed_seconds']=time.time()-started
    (w/'accepted-verification-commands.json').write_text(json.dumps(manifest,indent=2))
    print((w/(label+'.log')).read_text(),flush=True)
    if record['returncode']!=0:
        raise SystemExit('verification failed: '+label)
print('ALL PERFORMANCE COMPARISONS COMPLETED',flush=True)
