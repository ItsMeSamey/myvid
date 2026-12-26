#pragma once
#include <QDir>
#include <QDropEvent>
#include <QMimeData>
#include <QRegularExpression>
#include <QSet>
#include <QStringList>
#include <QUrl>
#include <algorithm>
#include <utility>

namespace media_sources {
struct Sources {
    QStringList values;
    QSet<QString> seen;
    bool local=false;
    bool empty()const{return values.isEmpty();}
    void add(QString value,bool file){
        local|=file;
        if(!seen.contains(value)){seen.insert(value);values.append(std::move(value));}
    }
    QString editorText()const{
        QStringList lines;
        for(const auto& v:values)
            lines.append(v.startsWith('/')?QString::fromUtf8(QUrl::fromLocalFile(v).toEncoded()):v);
        return lines.join('\n');
    }
};
inline bool localPath(Sources& out,const QString& path){
    if(!path.startsWith('/')||path.contains(QChar::Null)||QString::fromUtf8(path.toUtf8())!=path)return false;
    out.add(path,true);return true;
}
inline bool uri(Sources& out,const QString& raw,bool allowFile){
    if(raw.isEmpty()||QString::fromUtf8(raw.toUtf8())!=raw||
       std::any_of(raw.begin(),raw.end(),[](QChar c){return c.isSpace()||c.isNull()||c.category()==QChar::Other_Control;}))return false;
    const QUrl url(raw,QUrl::StrictMode);
    if(!url.isValid())return false;
    if(allowFile&&url.isLocalFile()){
        if(url.hasQuery()||url.hasFragment()||!url.userInfo().isEmpty()||url.port(-1)!=-1)return false;
        // A POSIX file URL is not a remote UNC path. Check the literal
        // authority, including empty userinfo/port delimiters, before
        // interpreting path bytes. Decode the raw path rather than Qt's
        // potentially replacement-character-decoded local path.
        auto path=raw.mid(raw.indexOf(':')+1);
        if(path.startsWith("//")){
            const auto end=path.indexOf('/',2);
            if(end<0)return false;
            const auto authority=path.mid(2,end-2);
            if(!authority.isEmpty()&&authority.compare(QStringLiteral("localhost"),Qt::CaseInsensitive)!=0)return false;
            path=path.mid(end);
        }
        if(!path.startsWith('/'))return false;
        const auto bytes=QByteArray::fromPercentEncoding(path.toUtf8());
        const auto exact=QString::fromUtf8(bytes);
        if(exact.toUtf8()!=bytes)return false;
        return localPath(out,exact);
    }
    const auto scheme=url.scheme().toLower();
    if((scheme!="http"&&scheme!="https")||url.host().isEmpty())return false;
    // Preserve an already encoded URI including its percent-escape case,
    // signed query and fragments. Encode Unicode URI input through Qt.
    const bool ascii=std::all_of(raw.begin(),raw.end(),[](QChar c){return c.unicode()>=33&&c.unicode()<=126;});
    const auto value=ascii?scheme+raw.mid(raw.indexOf(':')):QString::fromUtf8(url.toEncoded());
    out.add(value,false);return true;
}
inline Sources uriList(const QByteArray& raw){
    Sources out;
    for(auto line:raw.split('\n')){
        if(line.endsWith('\r'))line.chop(1);
        if(line.isEmpty()||line.startsWith('#'))continue;
        const auto v=QString::fromUtf8(line);
        if(v.toUtf8()!=line||!uri(out,v,true))return {};
    }
    return out;
}
inline Sources text(const QString& text,bool strict){
    Sources out;
    for(auto token:text.split(QRegularExpression(QStringLiteral("\\s+")),Qt::SkipEmptyParts)){
        if(token.size()>2&&((token.front()=='<'&&token.back()=='>')||(token.front()=='"'&&token.back()=='"')||(token.front()=='\''&&token.back()=='\'')))token=token.mid(1,token.size()-2);
        if(token.startsWith("www.",Qt::CaseInsensitive))token.prepend("https://");
        if(!uri(out,token,!strict)&&strict)return {};
    }
    return out;
}
inline Sources fromMime(const QMimeData* mime,bool strictText){
    if(!mime)return {};
    if(mime->hasFormat(QStringLiteral("text/uri-list")))return uriList(mime->data(QStringLiteral("text/uri-list")));
    return mime->hasText()?text(mime->text(),strictText):Sources{};
}
inline Sources editor(const QString& raw){
    Sources out;
    for(const auto& line:raw.split('\n')){
        if(line.trimmed().isEmpty())continue;
        if(line.startsWith('/')){if(!localPath(out,line))return {};continue;}
        auto token=line.trimmed();
        if(token.startsWith("www.",Qt::CaseInsensitive))token.prepend("https://");
        if(!uri(out,token,true))return {};
    }
    return out;
}
inline Sources arguments(const QStringList& args){
    Sources out;
    for(const auto& v:args){
        if(v.isEmpty()||v.contains(QChar::Null))return {};
        if(v.startsWith(':'))return {};
        if(v.startsWith('/')){if(!localPath(out,v))return {};continue;}
        if(v.contains("://")||v.startsWith("file:",Qt::CaseInsensitive)){
            if(!uri(out,v,true))return {};
        }else if(v.startsWith("www.",Qt::CaseInsensitive)){
            if(!uri(out,"https://"+v,false))return {};
        }else if(!localPath(out,QDir::currentPath()+"/"+v))return {};
    }
    return out;
}
inline Sources remoteArguments(const QStringList& args){
    Sources out;
    for(const auto& v:args)if(!uri(out,v,false))return {};
    return out;
}
inline bool copyPossible(const QDropEvent& event){return event.possibleActions().testFlag(Qt::CopyAction);}
inline bool copyReceipt(QDropEvent& event,bool admitted){
    if(!admitted||!copyPossible(event)){event.ignore();return false;}
    event.setDropAction(Qt::CopyAction);event.accept();return true;
}
}
