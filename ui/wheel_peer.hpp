#pragma once

#include <sys/socket.h>
#include <fcntl.h>
#include <unistd.h>
#include <cstdio>
#include <cerrno>
#include <cstring>

// MyWM may deliberately mark itself non-dumpable (and pacman may replace
// its executable while running). The actual display and settings server
// must be the same live same-UID Unix peer. Never infer identity from a
// desktop label, config pathname, or an accessible but mismatched exe.
inline bool mywmWheelPeer(ucred display,ucred control) {
 if(display.pid<=0||display.pid!=control.pid||display.uid!=geteuid()||control.uid!=display.uid)return false;
 char path[64];
 const int prefix=std::snprintf(path,sizeof(path),"/proc/%d/",display.pid);
 if(prefix<=0||prefix+5>=int(sizeof(path)))return false;
 std::memcpy(path+prefix,"exe",4);
 char target[4096];
 const auto length=::readlink(path,target,sizeof(target)-1);
 if(length>=0){
  if(length==0||length>=ssize_t(sizeof(target)-1))return false;
  target[length]='\0';
  const auto *slash=std::strrchr(target,'/');
  const auto *name=slash?slash+1:target;
  return std::strcmp(name,"mywm")==0||std::strcmp(name,"mywm (deleted)")==0;
 }
 const int error=errno;
 // Only a kernel access restriction permits the bounded comm fallback.
 // ENOENT (exit), truncation, and all other failures are not identity.
 if(error!=EACCES&&error!=EPERM)return false;
 std::memcpy(path+prefix,"comm",5);
 const int fd=::open(path,O_RDONLY|O_CLOEXEC|O_NOFOLLOW);
 if(fd<0)return false;
 char comm[16];size_t used=0;bool complete=false;
 while(used<sizeof(comm)){
  const auto n=::read(fd,comm+used,sizeof(comm)-used);
  if(n>0)used+=size_t(n);
  else if(n==0){complete=true;break;}
  else if(errno!=EINTR)break;
 }
 ::close(fd);
 return complete&&used==5&&std::memcmp(comm,"mywm\n",5)==0;
}
