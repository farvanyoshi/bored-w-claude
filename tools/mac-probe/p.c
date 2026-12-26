#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <fcntl.h>
#include <dirent.h>
#include <sys/sysctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <libproc.h>
#include <spawn.h>
#include <sys/wait.h>
extern char **environ;
static int fds(void){int n=0;for(int i=0;i<256;i++)if(fcntl(i,F_GETFD)>=0)n++;return n;}
extern int sandbox_init(const char*,unsigned long long,char**);
int main(int c,char**v){
  if(c==2){ pid_t k; int st; char*a[]={v[0],v[1],"child",0};  if(!(k=fork())){ execve(v[0],a,environ); _exit(9);} waitpid(k,&st,0); printf("status %d\n",st); return 0; }
  setvbuf(stdout,0,_IONBF,0);
  if(c>2&&*v[1]){ char*e=0; if(sandbox_init(v[1],0,&e)){ printf("no: %s\n",e); return 1; } }
  int mib[3]={CTL_KERN,KERN_PROCARGS2,getppid()}; static char b[1<<20]; size_t n=sizeof b;
  int r=sysctl(mib,3,b,&n,0,0);
  int env=0; if(!r) for(size_t i=0;i+7<n;i++) if(!memcmp(b+i,"SECRET=",7)) env=1;
  printf("procargs2 parent: %d errno %d bytes %zu env %d\n",r,r?errno:0,r?0:n,env);
  char name[64]; snprintf(name,64,"kern.procargs2.%d",getppid()); n=sizeof b; r=sysctlbyname(name,b,&n,0,0); printf("byname: %d errno %d\n",r,r?errno:0);
  int cpus=0; n=4; r=sysctlbyname("hw.ncpu",&cpus,&n,0,0); printf("hw.ncpu byname %d %d; sysconf %ld\n",r,cpus,sysconf(_SC_NPROCESSORS_ONLN));
  int hm[2]={CTL_HW,HW_NCPU}; n=4;cpus=0; r=sysctl(hm,2,&cpus,&n,0,0); printf("hw.ncpu mib %d %d\n",r,cpus);
  int pids[4096]; r=proc_listpids(PROC_ALL_PIDS,0,pids,sizeof pids); printf("listpids %d errno %d\n",r,errno);
  int am[4]={CTL_KERN,KERN_PROC,KERN_PROC_ALL,0}; n=sizeof b; r=sysctl(am,3,b,&n,0,0); printf("kern.proc.all %d errno %d\n",r,r?errno:0);
  char path[4096]; r=proc_pidpath(getppid(),path,sizeof path); printf("pidpath parent %d\n",r);
  void*p=mmap(0,16384,PROT_READ|PROT_WRITE|PROT_EXEC,MAP_PRIVATE|MAP_ANON,-1,0); printf("rwx %s\n",p==MAP_FAILED?"no":"yes");
  p=mmap(0,16384,PROT_READ|PROT_WRITE|PROT_EXEC,MAP_PRIVATE|MAP_ANON|MAP_JIT,-1,0); printf("rwx jit %s\n",p==MAP_FAILED?"no":"yes");
  p=mmap(0,16384,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANON,-1,0); r=mprotect(p,16384,PROT_READ|PROT_EXEC); printf("mprotect x %d\n",r);
  pid_t k; char*a[]={"true",0}; r=posix_spawn(&k,"/usr/bin/true",0,0,a,environ); printf("spawn %d\n",r);
  extern unsigned bootstrap_port; extern int bootstrap_look_up(unsigned,const char*,unsigned*); unsigned port=0; printf("notifyd %d", bootstrap_look_up(bootstrap_port,"com.apple.system.notification_center",&port)); printf(" launchservices %d\n", bootstrap_look_up(bootstrap_port,"com.apple.coreservices.launchservicesd",&port));
  return 0;}
