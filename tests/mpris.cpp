// SPDX-License-Identifier: MIT
#include <QCoreApplication>
#include <QEventLoop>
#include <QHash>
#include <QXmlStreamReader>
#include "../ui/mpris.hpp"
#include <cstdio>
#include <cstdlib>
#include <vector>

static void require(bool ok,const char* test){
 if(!ok){std::fprintf(stderr,"MPRIS FAIL: %s\n",test);std::exit(12);}
}
static QDBusMessage call(const QDBusConnection& peer,const QString& service,const QString& iface,const QString& method,const QVariantList& args={}){
 auto request=QDBusMessage::createMethodCall(service,"/org/mpris/MediaPlayer2",iface,method);request.setArguments(args);
 QDBusPendingCallWatcher pending(peer.asyncCall(request,2000));
 if(!pending.isFinished()){QEventLoop wait;QObject::connect(&pending,&QDBusPendingCallWatcher::finished,&wait,&QEventLoop::quit);if(!pending.isFinished())wait.exec();}
 return pending.reply();
}
int main(int argc,char** argv){
 QCoreApplication app(argc,argv);
 constexpr auto player="org.mpris.MediaPlayer2.Player";constexpr auto props="org.freedesktop.DBus.Properties";
 QHash<QString,QString> state{{"path","/fixture/repeated.mp4"},{"idle-active","no"},{"pause","yes"},{"duration","10"},{"time-pos","1"},{"speed","1"},{"volume","100"},{"playlist-count","2"},{"media-title","fixture"}};
 quint64 serial=41;std::vector<QPair<quint64,qlonglong>> seeks;
 auto read=[&](const char* key){return state.value(QString::fromLatin1(key));};
 auto command=[&](const char* action,QString value,QString){if(QByteArray(action)=="seek")seeks.emplace_back(serial,qRound64(value.toDouble()*1000000.));};
#ifdef MYVID_MPRIS_BASELINE
 MediaBus media(read,command,[]{},[]{},&app);
#else
 MediaBus media(read,command,[&]{return serial;},[&](quint64 owner,qlonglong at){seeks.emplace_back(owner,at);},[]{},[]{},&app);
#endif
 require(media.ownsMpris,"private service registered");
 const auto peer=QDBusConnection::connectToBus(QDBusConnection::SessionBus,"myvid-mpris-test-peer");
 require(peer.isConnected()&&peer.baseService()!=media.bus.baseService(),"separate real D-Bus client");
 const auto description=call(peer,media.service,"org.freedesktop.DBus.Introspectable","Introspect");
 require(description.type()==QDBusMessage::ReplyMessage&&description.arguments().size()==1,"normal Introspectable reply");
 QXmlStreamReader xml(description.arguments()[0].toString());
 bool node=false,playerInterface=false,typedSeek=false,queueInterface=false,propertiesInterface=false,introspectInterface=false,qaInterface=false;
 QString currentInterface,currentMethod;
 QStringList seekArgs;
 while(!xml.atEnd()){
  xml.readNext();
  if(xml.isStartElement()){
   if(xml.name()==u"node")node=true;
   else if(xml.name()==u"interface"){
    currentInterface=xml.attributes().value("name").toString();
    playerInterface|=currentInterface==player;queueInterface|=currentInterface=="org.myvid.Queue";
    propertiesInterface|=currentInterface==props;introspectInterface|=currentInterface=="org.freedesktop.DBus.Introspectable";
    qaInterface|=currentInterface=="org.myvid.Diagnostics";
   }else if(xml.name()==u"method")currentMethod=xml.attributes().value("name").toString();
   else if(xml.name()==u"arg"&&currentInterface==player&&currentMethod=="SetPosition")seekArgs.append(xml.attributes().value("type").toString());
  }else if(xml.isEndElement()){
   if(xml.name()==u"method"){if(currentInterface==player&&currentMethod=="SetPosition")typedSeek=seekArgs==QStringList{"o","x"};currentMethod.clear();}
   else if(xml.name()==u"interface")currentInterface.clear();
  }
 }
 require(!xml.hasError()&&node&&playerInterface&&typedSeek&&queueInterface&&propertiesInterface&&introspectInterface&&!qaInterface,"well-formed public interfaces and typed SetPosition without QA");
 auto value=[&](const char* key){
  auto reply=call(peer,media.service,props,"Get",{QString(player),QString(key)});
  require(reply.type()==QDBusMessage::ReplyMessage&&reply.arguments().size()==1,"Get property reply");
  return reply.arguments()[0].value<QDBusVariant>().variant();
 };
 auto track=[&]{return qdbus_cast<QVariantMap>(value("Metadata")).value("mpris:trackid").value<QDBusObjectPath>();};
 auto seek=[&](const QDBusObjectPath& id,qlonglong at){
  auto reply=call(peer,media.service,player,"SetPosition",{QVariant::fromValue(id),QVariant::fromValue(at)});
  require(reply.type()==QDBusMessage::ReplyMessage,"valid SetPosition uses no-op reply for rejected positions");
 };
 media.publish();
 const auto first=track();require(!first.path().isEmpty(),"initial real metadata object path");
 seek(first,2'250'000);require(seeks==std::vector<QPair<quint64,qlonglong>>{{41,2'250'000}},"current valid microsecond position exact");
 serial=42; // same URL, same all other property inputs
 media.publish();
 seek(first,7'000'000);require(seeks.size()==1,"stale prior same-path row cannot seek current row");
 const auto second=track();require(second.path()!=first.path(),"duplicate path has fresh loaded-row ID");
 const auto published=qdbus_cast<QVariantMap>(media.previous.value("Metadata")).value("mpris:trackid").value<QDBusObjectPath>();
 require(published==second,"serial-only change publishes new metadata");
 seek(second,1234567);seek(second,10'000'000);
 require(seeks.size()==3&&seeks[1]==QPair<quint64,qlonglong>{42,1234567}&&seeks[2]==QPair<quint64,qlonglong>{42,10'000'000},"valid bounds and current owner");
 seek(second,-1);seek(second,10'000'001);seek(QDBusObjectPath("/org/mpris/MediaPlayer2/TrackList/NoTrack"),1);
 require(seeks.size()==3,"negative/outside/no-track cannot seek");
 auto invalid=call(peer,media.service,player,"SetPosition",{second.path(),QVariant::fromValue(qlonglong(1))});
 require(invalid.type()==QDBusMessage::ErrorMessage&&seeks.size()==3,"string instead of object path rejected");
 invalid=call(peer,media.service,player,"SetPosition",{QVariant::fromValue(second),1.0});
 require(invalid.type()==QDBusMessage::ErrorMessage&&seeks.size()==3,"double instead of int64 rejected");
 state["duration"]="0";seek(second,0);require(seeks.size()==3&&!value("CanSeek").toBool(),"unknown duration cannot absolute seek");
 state["duration"]="10";state["idle-active"]="yes";seek(second,1);require(seeks.size()==3&&!value("CanSeek").toBool(),"inactive row cannot seek");
 state["idle-active"]="no";serial=43;media.publish();seek(second,1);
 require(seeks.size()==3&&track().path()!=second.path(),"reopen same row rejects previous lifetime");
 require(value("MinimumRate").toDouble()==.3&&value("MaximumRate").toDouble()==4.0,"advertises actual speed control range");
 std::puts("MPRIS PASS: real D-Bus same-path row/metadata, stale/valid/bounds/type/idle/reopen");
}
