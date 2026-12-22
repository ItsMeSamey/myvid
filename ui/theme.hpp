#pragma once
#include <QtWidgets>

// The standalone Wayland session does not load KDE's platform theme plugin.
class DesktopTheme final : public QObject {
 QFileSystemWatcher watcher;
 QString path=QDir(QStandardPaths::writableLocation(QStandardPaths::ConfigLocation)).filePath("kdeglobals");
 QPalette native;
 void apply(){
  QSettings settings(path,QSettings::IniFormat);
  auto palette=native;
  auto read=[&](const QString& key,QPalette::ColorRole role){
   auto value=settings.value(key);auto parts=value.toStringList();
   if(parts.size()!=3)parts=value.toString().split(',');
   if(parts.size()!=3)return;
   bool a,b,c;int r=parts[0].toInt(&a),g=parts[1].toInt(&b),bl=parts[2].toInt(&c);
   if(a&&b&&c&&r>=0&&r<=255&&g>=0&&g<=255&&bl>=0&&bl<=255)palette.setColor(role,QColor(r,g,bl));
  };
  read("Colors:Window/BackgroundNormal",QPalette::Window);
  read("Colors:Window/ForegroundNormal",QPalette::WindowText);
  read("Colors:View/BackgroundNormal",QPalette::Base);
  read("Colors:View/BackgroundAlternate",QPalette::AlternateBase);
  read("Colors:View/ForegroundNormal",QPalette::Text);
  read("Colors:Button/BackgroundNormal",QPalette::Button);
  read("Colors:Button/ForegroundNormal",QPalette::ButtonText);
  read("Colors:Selection/BackgroundNormal",QPalette::Highlight);
  read("Colors:Selection/ForegroundNormal",QPalette::HighlightedText);
  read("Colors:View/ForegroundLink",QPalette::Link);
  auto base=palette.color(QPalette::Window),fg=palette.color(QPalette::WindowText);
  auto blend=[&](int n){return QColor((base.red()*(100-n)+fg.red()*n)/100,(base.green()*(100-n)+fg.green()*n)/100,(base.blue()*(100-n)+fg.blue()*n)/100);};
  palette.setColor(QPalette::Mid,blend(25));palette.setColor(QPalette::Midlight,blend(12));
  qApp->setPalette(palette);qApp->setProperty("desktopColorScheme",settings.value("General/ColorScheme").toString());
  auto icons=settings.value("Icons/Theme").toString();if(!icons.isEmpty())QIcon::setThemeName(icons);
  if(QFile::exists(path)&&!watcher.files().contains(path))watcher.addPath(path);
 }
public:
 DesktopTheme():native(qApp->palette()){
  if(QFile::exists(path)){apply();connect(&watcher,&QFileSystemWatcher::fileChanged,this,[this]{QTimer::singleShot(100,this,[this]{apply();});});}
 }
};
