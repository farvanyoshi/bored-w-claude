# What the confined processes were refused: reads strace -f logs.
import re,sys,collections
refused=collections.Counter(); used=collections.Counter(); sites=collections.defaultdict(set)
for path in sys.argv[1:]:
    site=path.split('/')[-1][:-3]
    tids=set(); armed=set(); pend={}; roots=set()
    with open(path,errors='replace') as f:
        for l in f:
            m=re.match(r'(\d+)\s+(.*)',l)
            if not m: continue
            t=int(m[1]); r=m[2]
            if 'execve(' in r and '--no-zygote-sandbox' in r and '--type=zygote' in r: tids.add(t)
            if t not in tids: continue
            if 'SECCOMP_MODE_FILTER' in r and t not in armed and not roots:
                armed.add(t); roots.add(t); continue
            if t not in armed: continue
            rm=re.match(r'<\.\.\. (\w+) resumed>(.*)',r); cm=re.match(r'(\w+)\(',r)
            if cm:
                name=cm[1]; full=r; used[name]+=1
                if 'unfinished' in r: pend[t]=r.replace(' <unfinished ...>','')
            elif rm:
                name=rm[1]; full=pend.pop(t,name+'(')+rm[2]
            else: continue
            ret=re.search(r'\)\s+=\s+(-?\d+|\?)(.*)$',full)
            if not ret: continue
            if name.startswith('clone') and ret[1].isdigit() and int(ret[1])>0:
                tids.add(int(ret[1])); armed.add(int(ret[1]))
            if ret[2].strip().startswith(('EPERM','EACCES','ENOSYS')):
                key=re.sub(r'0x[0-9a-f]+','X',full[:110]); key=re.sub(r'/proc/\d+','/proc/N',key)
                key=re.sub(r'\d{3,}','N',key)
                refused[key]+=1; sites[key].add(site)
    print(site,'threads and children:',len(tids))
print('--- refused')
for k,v in refused.most_common(60): print(v,len(sites[k]),k)
print('--- calls used',len(used)); print(' '.join(sorted(used)))
