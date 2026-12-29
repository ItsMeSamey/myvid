#pragma once
#include <QtDBus>
#include <functional>
#include <array>
#include <cmath>
#include <limits>
class MediaBus : public QDBusVirtualObject {
public:
 using Read=std::function<QString(const char*)>;
 using Command=std::function<void(const char*,QString,QString)>;
 using TrackSerial=std::function<quint64()>;
 using ScopedPosition=std::function<void(quint64,qlonglong)>;
 Read read; Command command; TrackSerial trackSerial; ScopedPosition scopedPosition; std::function<void()> raise,quit;
 static constexpr double minRate=.3,maxRate=4.; // matches the UI control's supported range
#ifdef MYVID_QA
 std::function<QVariantMap()> diagnostics,memoryDiagnostics;
#endif
 QDBusConnection bus=QDBusConnection::sessionBus();
 QString service="org.mpris.MediaPlayer2.myvid.instance"+QString::number(QCoreApplication::applicationPid());
 bool ownsQueue=false,ownsMpris=false;
 bool canPublishArtwork()const{return ownsMpris&&bus.isConnected();}
 std::function<int(const QStringList&)> enqueue;
 std::function<int(const QString&)> openUri;
 QVariantMap previous;
 std::array<QString,9> publishedInputs;quint64 publishedSerial=0;bool published=false;
 MediaBus(Read r,Command c,TrackSerial s,ScopedPosition seek,std::function<void()> a,std::function<void()> q,QObject* parent):QDBusVirtualObject(parent),read(r),command(c),trackSerial(s),scopedPosition(seek),raise(a),quit(q){
  const bool objectRegistered=bus.registerVirtualObject("/org/mpris/MediaPlayer2",this);const bool serviceRegistered=bus.registerService(service);ownsMpris=objectRegistered&&serviceRegistered;ownsQueue=bus.registerService("org.myvid.Queue");
 }
 ~MediaBus(){if(ownsQueue)bus.unregisterService("org.myvid.Queue");bus.unregisterService(service);bus.unregisterObject("/org/mpris/MediaPlayer2");}
 QString introspect(const QString&)const override{return QStringLiteral(R"(
 <interface name="org.mpris.MediaPlayer2">
 <method name="Raise"/><method name="Quit"/>
 <property name="Identity" type="s" access="read"/><property name="DesktopEntry" type="s" access="read"/>
 <property name="CanRaise" type="b" access="read"/><property name="CanQuit" type="b" access="read"/>
 <property name="HasTrackList" type="b" access="read"/><property name="SupportedUriSchemes" type="as" access="read"/><property name="SupportedMimeTypes" type="as" access="read"/>
 </interface><interface name="org.mpris.MediaPlayer2.Player">
 <method name="Play"/><method name="Pause"/><method name="PlayPause"/><method name="Stop"/><method name="Next"/><method name="Previous"/>
 <method name="Seek"><arg type="x" direction="in"/></method><method name="SetPosition"><arg type="o" direction="in"/><arg type="x" direction="in"/></method><method name="OpenUri"><arg type="s" direction="in"/></method>
 <property name="PlaybackStatus" type="s" access="read"/><property name="Metadata" type="a{sv}" access="read"/><property name="Position" type="x" access="read"/>
 <property name="Rate" type="d" access="readwrite"/><property name="Volume" type="d" access="readwrite"/><property name="MinimumRate" type="d" access="read"/><property name="MaximumRate" type="d" access="read"/>
 <property name="CanControl" type="b" access="read"/><property name="CanPlay" type="b" access="read"/><property name="CanPause" type="b" access="read"/><property name="CanSeek" type="b" access="read"/><property name="CanGoNext" type="b" access="read"/><property name="CanGoPrevious" type="b" access="read"/>
 </interface>
 <interface name="org.myvid.Queue"><method name="Enqueue"><arg name="urls" type="as" direction="in"/></method></interface>
)")
#ifdef MYVID_QA
 + QStringLiteral(R"(<interface name="org.myvid.Diagnostics"><method name="GetPlaybackStats"><arg name="stats" type="a{sv}" direction="out"/></method><method name="GetVideoMemoryStats"><arg name="stats" type="a{sv}" direction="out"/></method></interface>)")
#endif
 ;}
 quint64 activeSerial()const{return !read("path").isEmpty()&&read("idle-active")=="no"?trackSerial():0;}
 static QDBusObjectPath trackId(quint64 serial){return QDBusObjectPath("/org/itsmesamey/myvid/track/t"+QString::number(serial));}
 qlonglong durationUs()const{
  const double duration=read("duration").toDouble();
  const long double micros=static_cast<long double>(duration)*1000000.L;
  if(!std::isfinite(duration)||micros<=0||micros>std::numeric_limits<qlonglong>::max())return 0;
  return qlonglong(micros);
 }
 QVariantMap values(QString iface)const{
  if(iface=="org.mpris.MediaPlayer2")return {{"Identity","MyVid"},{"DesktopEntry","myvid"},{"CanRaise",true},{"CanQuit",true},{"HasTrackList",false},{"SupportedUriSchemes",QStringList{"file","http","https"}},{"SupportedMimeTypes",QStringList{"video/mp4","video/x-matroska","audio/mpeg"}}};
  if(iface!="org.mpris.MediaPlayer2.Player")return {};
  const auto serial=activeSerial();const bool active=serial!=0;const auto duration=durationUs();
  QVariantMap meta;
  if(active)meta={{"mpris:trackid",QVariant::fromValue(trackId(serial))},{"xesam:title",read("media-title")},{"mpris:length",duration}};
  if(active&&!read("art-url").isEmpty())meta.insert("mpris:artUrl",read("art-url"));
  return {{"PlaybackStatus",!active?"Stopped":read("pause")=="yes"?"Paused":"Playing"},{"Metadata",meta},{"Position",qlonglong(read("time-pos").toDouble()*1000000)},{"Rate",read("speed").toDouble()},{"Volume",read("volume").toDouble()/100},{"MinimumRate",minRate},{"MaximumRate",maxRate},{"CanControl",true},{"CanPlay",active},{"CanPause",active},{"CanSeek",active&&duration>0},{"CanGoNext",read("playlist-count").toInt()>1},{"CanGoPrevious",read("playlist-count").toInt()>1}};
 }
 void publish(){
  // Position is sampled on demand, not emitted. Avoid rebuilding the two
  // QVariantMaps at every video/UI tick when all advertised values agree.
  const std::array<const char*,9> keys{"path","idle-active","pause","media-title","duration","art-url","speed","volume","playlist-count"};
  std::array<QString,9> current;for(size_t i=0;i<keys.size();++i)current[i]=read(keys[i]);
  const auto serial=activeSerial();
  if(published&&current==publishedInputs&&serial==publishedSerial)return;published=true;publishedInputs=std::move(current);publishedSerial=serial;
  auto now=values("org.mpris.MediaPlayer2.Player");now.remove("Position");QVariantMap changed;for(auto i=now.begin();i!=now.end();++i)if(previous.value(i.key())!=i.value())changed.insert(i.key(),i.value());if(changed.isEmpty())return;previous=now;auto signal=QDBusMessage::createSignal("/org/mpris/MediaPlayer2","org.freedesktop.DBus.Properties","PropertiesChanged");signal<<QString("org.mpris.MediaPlayer2.Player")<<changed<<QStringList{};bus.send(signal);}
 bool handleMessage(const QDBusMessage& m,const QDBusConnection& c)override{
  auto a=m.arguments();auto method=m.member();auto iface=m.interface();
  // Let Qt's virtual-object dispatcher answer its standard introspection.
  if(iface=="org.freedesktop.DBus.Introspectable"&&method=="Introspect")return false;
  auto admitted=[&](int result){
   if(result==0)c.send(m.createReply());
   else if(result==-1)c.send(m.createErrorReply(QDBusError::InvalidArgs,"No valid media URLs"));
   else c.send(m.createErrorReply(QDBusError::Failed,"Player unavailable"));
   return true;
  };
  if(iface=="org.myvid.Queue"&&method=="Enqueue"&&a.size()==1&&enqueue)return admitted(enqueue(qdbus_cast<QStringList>(a[0])));
  if(iface=="org.mpris.MediaPlayer2.Player"&&method=="OpenUri")return admitted(a.size()==1&&a[0].metaType()==QMetaType::fromType<QString>()&&openUri?openUri(a[0].toString()):-1);
#ifdef MYVID_QA
  if(iface=="org.myvid.Diagnostics"&&method=="GetPlaybackStats"&&a.isEmpty()&&diagnostics){c.send(m.createReply(QVariant::fromValue(diagnostics())));return true;}
  if(iface=="org.myvid.Diagnostics"&&method=="GetVideoMemoryStats"&&a.isEmpty()&&memoryDiagnostics){c.send(m.createReply(QVariant::fromValue(memoryDiagnostics())));return true;}
#endif
  if(iface=="org.freedesktop.DBus.Properties"){
   if(method=="GetAll"&&a.size()==1){c.send(m.createReply(QVariant::fromValue(values(a[0].toString()))));return true;}
   if(method=="Get"&&a.size()==2){auto v=values(a[0].toString());if(v.contains(a[1].toString())){c.send(m.createReply(QVariant::fromValue(QDBusVariant(v.value(a[1].toString())))));return true;}}
   if(method=="Set"&&a.size()==3&&a[0].toString()=="org.mpris.MediaPlayer2.Player"){auto key=a[1].toString();auto n=qvariant_cast<QDBusVariant>(a[2]).variant().toDouble();if(key=="Rate"||key=="Volume"){command("set",key=="Rate"?"speed":"volume",QString::number(key=="Rate"?qBound(minRate,n,maxRate):qBound(0.0,n*100,200.0)));c.send(m.createReply());return true;}}
  }else if(iface=="org.mpris.MediaPlayer2"){if(method=="Raise")raise();else if(method=="Quit")quit();else return false;c.send(m.createReply());return true;}
  else if(iface=="org.mpris.MediaPlayer2.Player"){
   if(method=="Play")command("set","pause","no");else if(method=="Pause")command("set","pause","yes");else if(method=="PlayPause")command("cycle","pause",{});else if(method=="Stop")command("stop",{},{});else if(method=="Next")command("playlist-next","force",{});else if(method=="Previous")command("playlist-prev","force",{});else if(method=="Seek"&&a.size()==1)command("seek",QString::number(a[0].toLongLong()/1000000.0),"relative");else if(method=="SetPosition"){
    if(a.size()!=2||a[0].metaType()!=QMetaType::fromType<QDBusObjectPath>()||a[1].metaType()!=QMetaType::fromType<qlonglong>()){
     c.send(m.createErrorReply(QDBusError::InvalidArgs,"Expected track object path and position in microseconds"));return true;
    }
    const auto serial=activeSerial();const auto position=a[1].toLongLong(),duration=durationUs();
    // A structurally valid stale/unknown/out-of-bounds request is a no-op.
    // The caller also carries the serial through actor-side seek admission.
    if(serial&&duration>0&&position>=0&&position<=duration&&a[0].value<QDBusObjectPath>()==trackId(serial))
     scopedPosition(serial,position);
   }else return false;c.send(m.createReply());return true;
  }
  c.send(m.createErrorReply(QDBusError::UnknownMethod,"Unsupported operation"));return true;
 }
};
