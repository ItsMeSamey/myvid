#pragma once
#include <QtWidgets>
#include <memory>

// Qt's configured platform theme owns the live application palette/icons.
// Only a standalone session without a platform theme needs a KDE settings
// fallback; never install an application-specific light/dark palette.
class DesktopTheme final : public QObject {
 std::unique_ptr<QFileSystemWatcher> watcher;
 std::unique_ptr<QTimer> debounce;
 QString path,dir,nativeIcons;
 QPalette native,stylePalette;
 QFont styleFont;
 bool applied=false,styleQueued=false,styleRefreshing=false;
 void scheduleStyles(){
  if(styleRefreshing||styleQueued||(qApp->palette()==stylePalette&&qApp->font()==styleFont))return;
  styleQueued=true;
  QTimer::singleShot(0,this,[this]{
   styleQueued=false;if(qApp->palette()==stylePalette&&qApp->font()==styleFont)return;
   stylePalette=qApp->palette();styleFont=qApp->font();styleRefreshing=true;
   // Qt's QSS caches inherited roles/font. A live platform transition
   // can otherwise leave old text/hover colors in an already-open panel.
   // Re-polish only on actual app palette/font changes, not per frame.
   QList<QPair<QPointer<QWidget>,QString>> popups;
   for(auto* widget:QApplication::allWidgets())if(widget->objectName()=="frostPopup"&&!widget->styleSheet().isEmpty())popups.append({widget,widget->styleSheet()});
   const auto global=qApp->styleSheet();qApp->setStyleSheet({});
   for(auto& entry:popups)if(entry.first)entry.first->setStyleSheet({});
   qApp->setStyleSheet(global);
   for(auto& entry:popups)if(entry.first)entry.first->setStyleSheet(entry.second);
   stylePalette=qApp->palette();styleFont=qApp->font();styleRefreshing=false;
  });
 }
 void paths(){
  if(QFileInfo::exists(dir)&&!watcher->directories().contains(dir))watcher->addPath(dir);
  if(QFileInfo::exists(path)&&!watcher->files().contains(path))watcher->addPath(path);
 }
 void apply(){
  auto palette=native;
  bool colors=false,window=false,foreground=false;
  QString icons=nativeIcons;
  if(QFileInfo(path).isReadable()){
   QSettings settings(path,QSettings::IniFormat);settings.sync();
   auto read=[&](const QString& key,QPalette::ColorRole role){
    auto value=settings.value(key);auto parts=value.toStringList();
    if(parts.size()!=3)parts=value.toString().split(',');
    if(parts.size()!=3)return false;
    bool a,b,c;const int r=parts[0].toInt(&a),g=parts[1].toInt(&b),bl=parts[2].toInt(&c);
    if(!a||!b||!c||r<0||r>255||g<0||g>255||bl<0||bl>255)return false;
    palette.setColor(role,QColor(r,g,bl));colors=true;return true;
   };
   window=read("Colors:Window/BackgroundNormal",QPalette::Window);
   foreground=read("Colors:Window/ForegroundNormal",QPalette::WindowText);
   read("Colors:View/BackgroundNormal",QPalette::Base);
   read("Colors:View/BackgroundAlternate",QPalette::AlternateBase);
   read("Colors:View/ForegroundNormal",QPalette::Text);
   read("Colors:Button/BackgroundNormal",QPalette::Button);
   read("Colors:Button/ForegroundNormal",QPalette::ButtonText);
   read("Colors:Selection/BackgroundNormal",QPalette::Highlight);
   read("Colors:Selection/ForegroundNormal",QPalette::HighlightedText);
   read("Colors:View/ForegroundLink",QPalette::Link);
   const auto systemIcons=settings.value("Icons/Theme").toString();if(!systemIcons.isEmpty())icons=systemIcons;
  }
  // The frost border and subtle hover tones are relative to the actual
  // system colors, never a guessed fixed palette. If no readable window
  // roles exist, keep the platform's default derived roles.
  if(window&&foreground){
   const auto base=palette.color(QPalette::Window),fg=palette.color(QPalette::WindowText);
   auto blend=[&](int n){return QColor((base.red()*(100-n)+fg.red()*n)/100,(base.green()*(100-n)+fg.green()*n)/100,(base.blue()*(100-n)+fg.blue()*n)/100);};
   palette.setColor(QPalette::Mid,blend(25));palette.setColor(QPalette::Midlight,blend(12));
  }
  if((colors||applied)&&qApp->palette()!=palette)qApp->setPalette(palette);
  applied=colors;
  if(QIcon::themeName()!=icons)QIcon::setThemeName(icons);
  paths(); // system settings may be atomically replaced
 }
public:
 // Connect once after the application's initial style setup. The native
 // palette stays owned by Qt; only stylesheet caches are refreshed.
 void trackStyles(){
  stylePalette=qApp->palette();styleFont=qApp->font();
  QObject::connect(qApp,&QGuiApplication::paletteChanged,this,[this]{scheduleStyles();});
  QObject::connect(qApp,&QGuiApplication::fontChanged,this,[this]{scheduleStyles();});
 }
 DesktopTheme(){
  if(!qEnvironmentVariable("QT_QPA_PLATFORMTHEME").isEmpty())return;
  const auto desktop=qEnvironmentVariable("XDG_CURRENT_DESKTOP").toLower();
  if(!desktop.isEmpty()&&!desktop.split(':').contains("mywm"))return;
  dir=QStandardPaths::writableLocation(QStandardPaths::ConfigLocation);
  if(dir.isEmpty()||!QFileInfo::exists(dir))return;
  path=QDir(dir).filePath("kdeglobals");native=qApp->palette();nativeIcons=QIcon::themeName();
  watcher=std::make_unique<QFileSystemWatcher>();debounce=std::make_unique<QTimer>();debounce->setSingleShot(true);
  QObject::connect(debounce.get(),&QTimer::timeout,this,[this]{apply();});
  auto changed=[this]{debounce->start(100);};
  QObject::connect(watcher.get(),&QFileSystemWatcher::fileChanged,this,changed);
  QObject::connect(watcher.get(),&QFileSystemWatcher::directoryChanged,this,changed);
  apply();
 }
};
