#pragma once
#include <QtWidgets>

// The standalone Wayland session does not load KDE's platform theme plugin.
class DesktopTheme final : public QObject {
 QFileSystemWatcher watcher;
 QString path=QDir(QStandardPaths::writableLocation(QStandardPaths::ConfigLocation)).filePath("kdeglobals");
 QPalette native;
 QString mode_="system";
 QSettings prefs{"myvid","myvid"};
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
  if(mode_!="system"){
   bool dark=mode_=="dark";
   auto color=[&](QPalette::ColorRole role,const char* night,const char* day){palette.setColor(role,QColor(dark?night:day));};
   color(QPalette::Window,"#292e34","#f3f4f5");
   color(QPalette::WindowText,"#bac2cb","#424953");
   color(QPalette::Base,"#303841","#ffffff");
   color(QPalette::Text,"#d9dce2","#26282c");
   color(QPalette::AlternateBase,"#454d57","#e1e4e8");
   color(QPalette::Highlight,"#526a80","#c1dcf4");
   color(QPalette::HighlightedText,"#ffffff","#152634");
   color(QPalette::Button,"#39434d","#e1e7ed");
   color(QPalette::ButtonText,"#d9dce2","#293644");
   color(QPalette::Link,"#91b9df","#3573a7");
  }
  auto base=palette.color(QPalette::Window),fg=palette.color(QPalette::WindowText);
  auto blend=[&](int n){return QColor((base.red()*(100-n)+fg.red()*n)/100,(base.green()*(100-n)+fg.green()*n)/100,(base.blue()*(100-n)+fg.blue()*n)/100);};
  palette.setColor(QPalette::Mid,blend(25));palette.setColor(QPalette::Midlight,blend(12));
  qApp->setPalette(palette);qApp->setProperty("desktopColorScheme",settings.value("General/ColorScheme").toString());
  auto icons=settings.value("Icons/Theme").toString();if(mode_!="system")icons=mode_=="dark"?"breeze-dark":"breeze";if(!icons.isEmpty())QIcon::setThemeName(icons);
  if(QFile::exists(path)&&!watcher.files().contains(path))watcher.addPath(path);
 }
public:
 QString mode()const{return mode_;}
 void setMode(QString mode){if(mode!="system"&&mode!="dark"&&mode!="light")return;mode_=mode;if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST"))prefs.setValue("theme",mode);apply();}
 DesktopTheme():native(qApp->palette()){
  mode_=prefs.value("theme","system").toString();if(mode_!="dark"&&mode_!="light")mode_="system";apply();
  if(QFile::exists(path)){apply();connect(&watcher,&QFileSystemWatcher::fileChanged,this,[this]{QTimer::singleShot(100,this,[this]{apply();});});}
 }
};
