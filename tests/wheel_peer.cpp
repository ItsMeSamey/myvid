// Private native Linux process identity oracle. The child owns both sockets;
// no real Wayland/control socket and no desktop process is accessed.
#include "../ui/wheel_peer.hpp"
#include <sys/un.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <cassert>
#include <string>
#include <filesystem>

static sockaddr_un address(const std::string& path) {
 sockaddr_un a{};a.sun_family=AF_UNIX;assert(path.size()<sizeof(a.sun_path));std::memcpy(a.sun_path,path.c_str(),path.size()+1);return a;
}
static int listener(const std::string& name) {
 int fd=::socket(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC,0);assert(fd>=0);auto a=address(name);
 assert(::bind(fd,reinterpret_cast<sockaddr*>(&a),sizeof(a))==0&&::listen(fd,2)==0);return fd;
}
static ucred peer(const std::string& name) {
 int fd=::socket(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC,0);assert(fd>=0);auto a=address(name);assert(::connect(fd,reinterpret_cast<sockaddr*>(&a),sizeof(a))==0);
 ucred p{};socklen_t size=sizeof(p);assert(::getsockopt(fd,SOL_SOCKET,SO_PEERCRED,&p,&size)==0&&size==sizeof(p));::close(fd);return p;
}
int main(int argc,char**argv) {
 if(argc==6&&std::strcmp(argv[1],"--peer")==0){
  assert(::prctl(PR_SET_NAME,argv[3],0,0,0)==0);
  // This is the disposable executable alone, never the running compositor.
  assert(::prctl(PR_SET_DUMPABLE,argv[4][0]=='1'?1:0,0,0,0)==0);
  const int a=listener(std::string(argv[2])+"/wl"),b=listener(std::string(argv[2])+"/ctl");
  const int fd=std::stoi(argv[5]);char ready=1;assert(::write(fd,&ready,1)==1);::close(fd);
  ::close(::accept(a,nullptr,nullptr));const int client=::accept(b,nullptr,nullptr);assert(client>=0);char done=0;assert(::read(client,&done,1)==1&&done==1);::close(client);::close(a);::close(b);
  return 0;
 }
 assert(argc==2);namespace fs=std::filesystem;
 const std::string root=argv[1];unsigned count=0;
 auto test=[&](const char* basename,const char* comm,bool dumpable,bool expected,bool deleted=false){
  const auto run=root+"/"+std::to_string(++count);fs::create_directory(run);
  const auto exe=run+"/"+basename;fs::copy_file("/proc/self/exe",exe);
  int ready[2];assert(::pipe(ready)==0);const auto pid=::fork();assert(pid>=0);
  if(pid==0){::close(ready[0]);const auto fd=std::to_string(ready[1]);::execl(exe.c_str(),exe.c_str(),"--peer",run.c_str(),comm,dumpable?"1":"0",fd.c_str(),nullptr);_exit(126);}
  ::close(ready[1]);char marker=0;assert(::read(ready[0],&marker,1)==1&&marker==1);::close(ready[0]);
  if(deleted)fs::remove(exe);
  // Keep the child alive by connecting only one socket first. SO_PEERCRED
  // records the real bound PID and UID, as in the application.
  const auto wl=peer(run+"/wl");
  assert(wl.pid==pid&&wl.uid==geteuid());
  char path[64],target[4096];std::snprintf(path,sizeof(path),"/proc/%d/exe",pid);
  const auto length=::readlink(path,target,sizeof(target));const int err=errno;
  if(dumpable)assert(length>0);
  else assert(length<0&&(err==EACCES||err==EPERM));
  // Second actual peer, with a child-side acknowledgement barrier to keep
  // the proc entry available until both identity checks have completed.
  int ctl=::socket(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC,0);assert(ctl>=0);auto addr=address(run+"/ctl");
  assert(::connect(ctl,reinterpret_cast<sockaddr*>(&addr),sizeof(addr))==0);
  ucred control{};socklen_t size=sizeof(control);assert(::getsockopt(ctl,SOL_SOCKET,SO_PEERCRED,&control,&size)==0);
  assert(mywmWheelPeer(wl,control)==expected);
  auto mismatch=control;mismatch.pid=::getpid();assert(!mywmWheelPeer(wl,mismatch));
  mismatch=control;mismatch.uid=wl.uid+1;assert(!mywmWheelPeer(wl,mismatch));
  char done=1;assert(::write(ctl,&done,1)==1);::close(ctl);int status=0;assert(::waitpid(pid,&status,0)==pid&&WIFEXITED(status)&&WEXITSTATUS(status)==0);
 };
 test("mywm","different",true,true);
 test("mywm","mywm",true,true,true);
 test("impostor","mywm",true,false);
 test("mywm","mywm",false,true);
 test("mywm","mywm_extra",false,false);
 test("impostor","other",false,false);
 puts("Wheel peer readable/deleted/non-dumpable and mismatched peer identities PASS");
}
