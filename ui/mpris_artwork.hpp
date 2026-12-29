#pragma once
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QIcon>
#include <QImage>
#include <QRandomGenerator>
#include <QUrl>
#include <cerrno>
#include <fcntl.h>
#include <linux/fs.h>
#include <linux/magic.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/vfs.h>
#include <unistd.h>
#include <utility>

// MPRIS needs a local URL readable by another same-user process. Keep
// optional generated images only on a verified runtime tmpfs. Retained
// directory descriptors anchor all mutations, even if the names are moved.
class MprisArtwork {
 struct Identity {
  dev_t dev=0;ino_t ino=0;
  bool operator==(const Identity& other)const{return dev==other.dev&&ino==other.ino;}
 };
 struct Record {QByteArray name;Identity id;bool empty()const{return name.isEmpty();}};
 QString runtimeRoot,installedIcon,publicDirectory;
 QByteArray directoryName;
 int rootFd=-1,dirFd=-1;
 Identity rootId,dirId;
 bool attempted=false,disabled=false;
 Record fallbackFile,current,previous,blocked;
 using Fence=void(*)(void*);

 static Identity identity(const struct stat& st){return {st.st_dev,st.st_ino};}
 static bool privateRamFd(int fd,Identity* out=nullptr){
  struct stat st{};struct statfs fs{};
  const bool ok=fd>=0&&::fstat(fd,&st)==0&&::fstatfs(fd,&fs)==0&&S_ISDIR(st.st_mode)&&
      st.st_uid==::geteuid()&&(st.st_mode&07777)==0700&&fs.f_type==TMPFS_MAGIC;
  if(ok&&out)*out=identity(st);
  return ok;
 }
 static int openRuntime(const QString& path,Identity* out=nullptr){
  if(!QDir::isAbsolutePath(path))return -1;
  const auto native=QFile::encodeName(QDir::cleanPath(path));
  const int fd=::open(native.constData(),O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC);
  if(!privateRamFd(fd,out)){if(fd>=0)::close(fd);return -1;}
  return fd;
 }
 static QByteArray randomName(const char* prefix){
  return QByteArray(prefix)+QByteArray::number(QRandomGenerator::system()->generate64(),16);
 }
 bool namedDirectory()const{
  Identity actualRoot,actualDir;
  if(!privateRamFd(rootFd,&actualRoot)||!(actualRoot==rootId)||
     !privateRamFd(dirFd,&actualDir)||!(actualDir==dirId))return false;
  // Check the externally-readable URL still identifies our directory.
  // This is a publication check, never authority for any write or unlink.
  const int visibleRoot=openRuntime(runtimeRoot,&actualRoot);
  if(visibleRoot<0)return false;
  const int visibleDir=::openat(visibleRoot,directoryName.constData(),O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC);
  const bool ok=actualRoot==rootId&&privateRamFd(visibleDir,&actualDir)&&actualDir==dirId;
  if(visibleDir>=0)::close(visibleDir);
  ::close(visibleRoot);
  return ok;
 }
 bool ensureDirectory(){
  if(attempted)return namedDirectory();
  attempted=true;
  if(!QDir::isAbsolutePath(runtimeRoot))return false;
  runtimeRoot=QDir::cleanPath(runtimeRoot);
  rootFd=openRuntime(runtimeRoot,&rootId);
  if(rootFd<0)return false;
  for(int tries=0;tries<8;++tries){
   const auto name=randomName("myvid-art-");
   if(::mkdirat(rootFd,name.constData(),0700)==0){
    const int fd=::openat(rootFd,name.constData(),O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC);
    if(!privateRamFd(fd,&dirId)){if(fd>=0)::close(fd);return false;}
    dirFd=fd;directoryName=name;
    publicDirectory=QDir(runtimeRoot).filePath(QString::fromLatin1(name));
    return namedDirectory();
   }
   if(errno!=EEXIST)return false;
  }
  return false;
 }
 bool absent(const QByteArray& name)const{
  struct stat st{};
  return dirFd>=0&&::fstatat(dirFd,name.constData(),&st,AT_SYMLINK_NOFOLLOW)!=0&&errno==ENOENT;
 }
 bool valid(const Record& item)const{
  struct stat st{};
  return dirFd>=0&&!item.empty()&&::fstatat(dirFd,item.name.constData(),&st,AT_SYMLINK_NOFOLLOW)==0&&
     S_ISREG(st.st_mode)&&st.st_uid==::geteuid()&&st.st_size>0&&identity(st)==item.id;
 }
 bool retire(Record& item){
  if(item.empty())return true;
  struct stat st{};
  if(::fstatat(dirFd,item.name.constData(),&st,AT_SYMLINK_NOFOLLOW)!=0){
   if(errno!=ENOENT)return false;
  }else{
   // Refuse a replaced member. The only unlink path is a managed leaf
   // in our original directory FD (no traversal or recursive deletion).
   if(!S_ISREG(st.st_mode)||st.st_uid!=::geteuid()||!(identity(st)==item.id))return false;
   if(::unlinkat(dirFd,item.name.constData(),0)!=0&&errno!=ENOENT)return false;
  }
  item={};return true;
 }
 void discard(Record item){if(!retire(item))blocked=std::move(item);}
 static bool regularReadable(const QString& path){
  const QFileInfo info(path);
  return info.isFile()&&!info.isSymLink()&&info.isReadable()&&info.size()>0;
 }
 QString url(const Record& item)const{
  return namedDirectory()&&valid(item)?QUrl::fromLocalFile(QDir(publicDirectory).filePath(QString::fromLatin1(item.name))).toString():QString();
 }
 QString installedFallback()const{
  return QDir::isAbsolutePath(installedIcon)&&regularReadable(installedIcon)?QUrl::fromLocalFile(installedIcon).toString():QString();
 }
 Record publish(const QByteArray& name,const QImage& image,const char* format
#ifdef MYVID_QA
 ,Fence fence=nullptr,void* data=nullptr
#endif
 ){
  if(disabled||image.isNull()||!namedDirectory()||!retire(blocked)||!absent(name))return {};
  Record temporary;
  int fd=-1;
  for(int tries=0;tries<8;++tries){
   temporary.name=randomName(".stage-");
   fd=::openat(dirFd,temporary.name.constData(),O_WRONLY|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC,0600);
   if(fd>=0)break;
   if(errno!=EEXIST)return {};
  }
  if(fd<0)return {};
  struct stat st{};
  if(::fstat(fd,&st)!=0||!S_ISREG(st.st_mode)||st.st_uid!=::geteuid()){
   ::close(fd);
   // No identity proof, so don't unlink an unverified replacement by name.
   disabled=true;return {};
  }
  temporary.id=identity(st);
  bool encoded=false;
  {
   QFile file;
   if(::fchmod(fd,0600)==0&&file.open(fd,QIODevice::WriteOnly,QFileDevice::DontCloseHandle)){
    encoded=image.save(&file,format)&&file.flush();
    file.close();
   }
  }
  if(::close(fd)!=0)encoded=false;
  if(!encoded){discard(std::move(temporary));return {};}
#ifdef MYVID_QA
  // The fixture can simulate loss of destination admission here, after
  // real image encoding and before the atomic no-replace rename.
  if(fence)fence(data);
#endif
  if(!namedDirectory()||!valid(temporary)||::syscall(SYS_renameat2,dirFd,temporary.name.constData(),dirFd,name.constData(),RENAME_NOREPLACE)!=0){
   discard(std::move(temporary));return {};
  }
  Record candidate{name,temporary.id};
  if(!namedDirectory()||!valid(candidate)){discard(std::move(candidate));return {};}
  return candidate;
 }
 QString previewImpl(quint64 generation,const QImage& image
#ifdef MYVID_QA
 ,Fence fence=nullptr,void* data=nullptr
#endif
 ){
  if(!generation||image.isNull()||!namedDirectory())return {};
  const auto name=QByteArray::number(generation)+".jpg";
  if(name==current.name){const auto existing=url(current);if(!existing.isEmpty())return existing;}
  if(name==previous.name){const auto existing=url(previous);if(!existing.isEmpty()){std::swap(current,previous);return existing;}}
  auto candidate=publish(name,image,"JPG"
#ifdef MYVID_QA
  ,fence,data
#endif
  );
  if(candidate.empty())return {};
  // Only after a complete new image exists may the older of the two
  // advertised previews retire. On failure, roll back the new candidate.
  // There is at most one transient candidate or one blocked cleanup.
  if(name!=current.name&&name!=previous.name&&!retire(previous)){
   discard(std::move(candidate));return {};
  }
  if(name!=current.name)previous=current;
  current=std::move(candidate);
  return url(current);
 }
public:
 static bool isVolatileRuntime(const QString& path){const int fd=openRuntime(path);if(fd<0)return false;::close(fd);return true;}
 explicit MprisArtwork(QString runtime=qEnvironmentVariable("XDG_RUNTIME_DIR"),
     QString fallback=QStringLiteral("/usr/share/icons/hicolor/scalable/apps/myvid.svg"))
  :runtimeRoot(std::move(runtime)),installedIcon(std::move(fallback)){}
 MprisArtwork(const MprisArtwork&)=delete;MprisArtwork& operator=(const MprisArtwork&)=delete;
 ~MprisArtwork(){
  if(dirFd>=0){
   retire(blocked);retire(previous);retire(current);retire(fallbackFile);
   // Remove only the original named, empty directory. Never recursively
   // clean a replacement. An externally moved original can remain empty.
   struct stat st{};
   if(::fstatat(rootFd,directoryName.constData(),&st,AT_SYMLINK_NOFOLLOW)==0&&
      S_ISDIR(st.st_mode)&&st.st_uid==::geteuid()&&identity(st)==dirId)
    ::unlinkat(rootFd,directoryName.constData(),AT_REMOVEDIR);
   ::close(dirFd);
  }
  if(rootFd>=0)::close(rootFd);
 }
 QString fallback(){
  if(ensureDirectory()){
   const auto existing=url(fallbackFile);if(!existing.isEmpty())return existing;
   auto candidate=publish("fallback.png",QIcon(":/myvid.svg").pixmap(128,128).toImage(),"PNG");
   if(!candidate.empty()){fallbackFile=std::move(candidate);const auto ready=url(fallbackFile);if(!ready.isEmpty())return ready;}
  }
  return installedFallback();
 }
 bool canPreview()const{return !disabled&&namedDirectory();}
 QString preview(quint64 generation,const QImage& image){return previewImpl(generation,image);}
 #ifdef MYVID_QA
 // Only invoked from the explicit isolated artwork fixture.
 QString previewForTest(quint64 generation,const QImage& image,Fence fence,void* data){return previewImpl(generation,image,fence,data);}
 #endif
};
