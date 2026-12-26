#pragma once
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QIcon>
#include <QImage>
#include <QSaveFile>
#include <QTemporaryDir>
#include <QUrl>
#include <fcntl.h>
#include <linux/magic.h>
#include <sys/stat.h>
#include <sys/vfs.h>
#include <unistd.h>
#include <memory>
#include <utility>

// MPRIS needs a local URL readable by another same-user process. Never
// create that optional cache on a disk-backed temp directory. The ordinary
// packaged icon is the read-only fallback when runtime RAM is unavailable.
class MprisArtwork {
 struct Identity {dev_t dev=0;ino_t ino=0;};
 QString runtimeRoot,installedIcon;
 std::unique_ptr<QTemporaryDir> directory;
 Identity identity;
 bool attempted=false;
 QString fallbackPath,current,previous;

 static bool privateRam(const QString& path,Identity* out=nullptr){
  if(!QDir::isAbsolutePath(path))return false;
  const auto native=QFile::encodeName(QDir::cleanPath(path));
  const int fd=::open(native.constData(),O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC);
  if(fd<0)return false;
  struct stat st{};struct statfs fs{};
  const bool ok=::fstat(fd,&st)==0&&::fstatfs(fd,&fs)==0&&S_ISDIR(st.st_mode)&&
      st.st_uid==::geteuid()&&(st.st_mode&07777)==0700&&fs.f_type==TMPFS_MAGIC;
  ::close(fd);
  if(ok&&out)*out={st.st_dev,st.st_ino};
  return ok;
 }
 bool currentDirectory()const{
  Identity actual;
  return directory&&directory->isValid()&&privateRam(directory->path(),&actual)&&
      actual.dev==identity.dev&&actual.ino==identity.ino;
 }
 bool ensureDirectory(){
  if(attempted)return currentDirectory();
  attempted=true;
  if(!privateRam(runtimeRoot))return false;
  auto scratch=std::make_unique<QTemporaryDir>(QDir(runtimeRoot).filePath("myvid-art-XXXXXX"));
  if(!scratch->isValid()||!privateRam(scratch->path(),&identity))return false;
  directory=std::move(scratch);return true;
 }
 static bool regularReadable(const QString& path){
  const QFileInfo info(path);
  return info.isFile()&&!info.isSymLink()&&info.isReadable()&&info.size()>0;
 }
 static bool pathOccupied(const QString& path){const QFileInfo info(path);return info.exists()||info.isSymLink();}
 static QString url(const QString& path){return QUrl::fromLocalFile(path).toString();}
 bool publish(const QString& path,const QImage& image,const char* format){
  if(image.isNull()||!currentDirectory()||(pathOccupied(path)&&!regularReadable(path)))return false;
  QSaveFile file(path);file.setDirectWriteFallback(false);
  if(!file.open(QIODevice::WriteOnly))return false;
  if(!file.setPermissions(QFileDevice::ReadOwner|QFileDevice::WriteOwner)||
     !image.save(&file,format)||!currentDirectory()){
   file.cancelWriting();return false;
  }
  // A reader sees only a complete image; the URL is not advertised until
  // commit succeeds. Never turn a failed encode into an empty art file.
  return file.commit()&&currentDirectory()&&regularReadable(path);
 }
 QString installedFallback()const{
  return QDir::isAbsolutePath(installedIcon)&&regularReadable(installedIcon)?url(installedIcon):QString();
 }
public:
 static bool isVolatileRuntime(const QString& path){return privateRam(path);}
 explicit MprisArtwork(QString runtime=qEnvironmentVariable("XDG_RUNTIME_DIR"),
     QString fallback=QStringLiteral("/usr/share/icons/hicolor/scalable/apps/myvid.svg"))
  :runtimeRoot(std::move(runtime)),installedIcon(std::move(fallback)){}
 ~MprisArtwork(){
  // The name is private, but if it was externally replaced do not let
  // QTemporaryDir clean up a different directory by that same name.
  if(directory&&!currentDirectory())directory->setAutoRemove(false);
 }
 QString fallback(){
  if(ensureDirectory()){
   const auto file=directory->filePath("fallback.png");
   if(fallbackPath==file&&regularReadable(file))return url(file);
   const auto image=QIcon(":/myvid.svg").pixmap(128,128).toImage();
   if(publish(file,image,"PNG")){fallbackPath=file;return url(file);}
  }
  return installedFallback();
 }
 bool canPreview()const{return currentDirectory();}
 QString preview(quint64 generation,const QImage& image){
  if(!generation||image.isNull()||!currentDirectory())return {};
  const auto file=directory->filePath(QString::number(generation)+".jpg");
  if(file==current&&regularReadable(file))return url(file);
  if(file==previous&&regularReadable(file)){std::swap(current,previous);return url(file);}
  if(pathOccupied(file)&&!regularReadable(file))return {};
  // Retain the last advertised file for readers which still hold its URL.
  // Remove only the older preview before creating the next one; if removal
  // fails, skip this optional new image rather than growing the cache.
  if(file!=current&&!previous.isEmpty()){
   if(pathOccupied(previous)&&!QFile::remove(previous))return {};
   previous.clear();
  }
  if(!publish(file,image,"JPG"))return {};
  if(file!=current){previous=current;current=file;}
  return url(file);
 }
};
