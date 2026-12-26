#include "../ui/media_sources.hpp"
#include <QGuiApplication>
#include <QVariant>
#include <cassert>
#include <cstdio>
// Wayland direct MIME receive supplies QByteArray via the virtual
// retrieveData hook. QMimeData::setData on text/uri-list instead stores
// a parsed QUrl list, normalizing its wire bytes *before* our parser.
class RawUriMime final : public QMimeData {
    QByteArray wire;
public:
    explicit RawUriMime(QByteArray bytes):wire(std::move(bytes)){}
    QStringList formats()const override {
        auto all=QMimeData::formats();all.append(QStringLiteral("text/uri-list"));return all;
    }
protected:
    QVariant retrieveData(const QString& format,QMetaType type)const override {
        if(format=="text/uri-list"&&type==QMetaType::fromType<QByteArray>())return QVariant(wire);
        return QMimeData::retrieveData(format,type);
    }
};
int main(int argc,char** argv){
 QGuiApplication app(argc,argv);
 using namespace media_sources;
 QMimeData plain;plain.setText("ordinary prose");
 assert(fromMime(&plain,true).empty());
 QMimeData mixed;mixed.setText("https://example.invalid/a ordinary prose");
 assert(fromMime(&mixed,true).empty());
 assert(fromMime(&mixed,false).values==QStringList{"https://example.invalid/a"});
 RawUriMime malformed("https://example.invalid/a\r\nftp://example.invalid/b\r\n");
 assert(fromMime(&malformed,true).empty());
 const QString name="/tmp/ leading\nline\rquote'\".mkv ";
 QMimeData local;local.setUrls({QUrl::fromLocalFile(name),QUrl::fromLocalFile(name)});
 const auto files=fromMime(&local,true);assert(files.local&&files.values==QStringList{name});
 assert(editor(files.editorText()).values==files.values);
 assert(arguments({name}).values==files.values);
 Sources forbidden;assert(!localPath(forbidden,QStringLiteral(":/myvid.svg"))&&forbidden.empty());
 assert(arguments({":/myvid.svg"}).empty()&&editor(":/myvid.svg").empty());
 auto invalidUtf16=QStringLiteral("/tmp/");invalidUtf16.append(QChar(0xd800));
 auto invalidUrl=QStringLiteral("https://example.invalid/");invalidUrl.append(QChar(0xd800));
 assert(!localPath(forbidden,invalidUtf16)&&forbidden.empty());
 assert(arguments({invalidUtf16}).empty()&&editor(invalidUtf16).empty());
 assert(remoteArguments({invalidUrl}).empty());
 RawUriMime localhost("file://LOCALHOST/tmp/line%0Abreak%20.mkv\r\n");
 assert(fromMime(&localhost,true).values==QStringList{"/tmp/line\nbreak .mkv"});
 // URI-list format is authoritative even when Qt cannot produce a useful
 // QUrl list. Never fall through to a different textual clipboard flavor.
 for(const auto& bad:QList<QByteArray>{"file://remote/tmp/x","file://@localhost/tmp/x",
      "file://localhost:/tmp/x","file://user@localhost/tmp/x","file://localhost:123/tmp/x",
      "file:///tmp/x?ignored=1","file:///tmp/x#ignored","file:///tmp/%FF",
      "file:///tmp/%00","file:///tmp/%GG","file:relative"}){
  const auto raw="file:///tmp/valid\r\n"+bad+"\r\n";
  RawUriMime invalidUri(raw);
  assert(invalidUri.data("text/uri-list")==raw);
  invalidUri.setText("https://example.invalid/fallback");
  assert(fromMime(&invalidUri,true).empty()&&fromMime(&invalidUri,false).empty());
 }
 RawUriMime onlyBad("file:///tmp/%FF\r\n");
 onlyBad.setText("https://example.invalid/fallback");
 assert(fromMime(&onlyBad,true).empty());
 const QString signedUrl="https://example.invalid/A%2fB?sig=%2F%20%25";
 RawUriMime remote(signedUrl.toUtf8()+"\r\n");
 assert(remote.data("text/uri-list")==signedUrl.toUtf8()+"\r\n");
 const auto urls=fromMime(&remote,true);assert(!urls.local&&urls.values==QStringList{signedUrl});
 // Ordinary in-process QMimeData is a different contract: the setter
 // canonicalizes into QUrls before any consumer can see the raw spelling.
 // Assert the observed normalization separately; do not claim that an
 // application can reconstruct data lost by its source before transfer.
 QMimeData normalizedPort;normalizedPort.setData("text/uri-list","file://localhost:/tmp/x\r\n");
 assert(!normalizedPort.data("text/uri-list").contains("localhost:"));
 assert(fromMime(&normalizedPort,true).values==QStringList{"/tmp/x"});
 QMimeData normalizedPercent;normalizedPercent.setData("text/uri-list","file:///tmp/%GG\r\n");
 assert(normalizedPercent.data("text/uri-list").contains("%25GG"));
 assert(fromMime(&normalizedPercent,true).values==QStringList{"/tmp/%GG"});
 QMimeData normalizedRemote;normalizedRemote.setData("text/uri-list",signedUrl.toUtf8()+"\r\n");
 const auto normalizedWire=normalizedRemote.data("text/uri-list");
 assert(normalizedWire.contains("A%2FB")&&normalizedWire!=remote.data("text/uri-list"));
 assert(fromMime(&normalizedRemote,true).values==QStringList{QString::fromUtf8(normalizedWire.trimmed())});
 RawUriMime both(QUrl::fromLocalFile(name).toEncoded()+"\r\n"+signedUrl.toUtf8()+"\r\n");
 const auto all=fromMime(&both,true);assert(all.local&&(all.values==QStringList{name,signedUrl}));
 QDropEvent move(QPointF(1,1),Qt::MoveAction,&local,Qt::LeftButton,Qt::ShiftModifier);
 assert(!copyReceipt(move,true)&&!move.isAccepted());
 QDropEvent accepted(QPointF(1,1),Qt::MoveAction|Qt::CopyAction,&local,Qt::LeftButton,Qt::ShiftModifier);
 assert(copyReceipt(accepted,true)&&accepted.isAccepted()&&accepted.dropAction()==Qt::CopyAction);
 assert(!copyReceipt(accepted,false)&&!accepted.isAccepted());
 std::puts("MEDIA_SOURCE_LIST_COPY_ADMISSION_PASS");
}
