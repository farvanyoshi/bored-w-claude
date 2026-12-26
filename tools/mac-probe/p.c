#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <sys/sysctl.h>
#include <sys/wait.h>
#include <libproc.h>
extern int sandbox_init(const char*,unsigned long long,char**);
static char b[1<<20];
static void look(const char*who,int pid){
  int mib[3]={CTL_KERN,KERN_PROCARGS2,pid}; size_t n=sizeof b; errno=0;
  int r=sysctl(mib,3,b,&n,0,0),e=errno,env=0; if(!r) for(size_t i=0;i+7<n;i++) if(!memcmp(b+i,"SECRET=",7)) env=1;
  char path[4096]; errno=0; int q=proc_pidpath(pid,path,sizeof path);
  printf("%-10s pid %d procargs2 %d errno %d secret %d | pidpath %d\n",who,pid,r,e,env,q);
}
int main(int c,char**v){
  setvbuf(stdout,0,_IONBF,0);
  if(c==2&&!strcmp(v[1],"wait")){ sleep(100); return 0; }
  if(c==3){ /* v[1]: profile, v[2]: sibling's pid. The parent has a secret. */
    int st; char pp[20]; sprintf(pp,"%d",getpid()); pid_t k=fork();
    if(!k){ execl(v[0],v[0],v[1],v[2],pp,(char*)0); _exit(9);} waitpid(k,&st,0); printf("status %d\n",st); return 0; }
  int sib=atoi(v[2]),par=atoi(v[3]),me=getpid();
  if(*v[1]){ char*e=0; if(sandbox_init(v[1],0,&e)){ printf("no: %s\n",e); return 1; } }
  look("self",me); look("parent",par); look("unrelated",sib); look("launchd",1);
  return 0; }
