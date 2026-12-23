#pragma once
#include <QtWidgets>
#include <QPainterPath>
#include <algorithm>
#include <cmath>
#include <functional>

// Only normal UI widgets receive this effect. The video stays on its
// native GPU presentation path. Replace sharp lower UI pixels within the
// overlapping higher layer with one tiny, premultiplied, cached crop.
class OverlapBlur final : public QGraphicsEffect {
    QPainterPath mask;
    QRect crop;
    QImage image, scratch, raw;
    bool sampled=false, blurred=false;
    int halo=12;
    std::function<bool(QRect,const QImage&)> composite;
    unsigned builds_=0;
    static QRgb weighted(const QRgb* px,const int* w){
        int r=0,g=0,b=0,a=0;
        for(int i=0;i<5;++i){r+=qRed(px[i])*w[i];g+=qGreen(px[i])*w[i];b+=qBlue(px[i])*w[i];a+=qAlpha(px[i])*w[i];}
        return qRgba((r+8)/16,(g+8)/16,(b+8)/16,(a+8)/16);
    }
    static void pass(const QImage& src,QImage& dst,bool horizontal){
        static constexpr int weights[]={1,4,6,4,1};
        const int w=src.width(),h=src.height();
        for(int y=0;y<h;++y){auto *out=reinterpret_cast<QRgb*>(dst.scanLine(y));
            for(int x=0;x<w;++x){
                QRgb p[5];
                for(int i=-2;i<=2;++i){const int yy=horizontal?y:qBound(0,y+i,h-1),xx=horizontal?qBound(0,x+i,w-1):x;
                    p[i+2]=reinterpret_cast<const QRgb*>(src.constScanLine(yy))[xx];}
                out[x]=weighted(p,weights);
            }
        }
    }
    bool rebuild(const QRectF& bounds,const QPixmap& sourcePixmap,const QPoint& offset){
        crop=mask.boundingRect().adjusted(-halo,-halo,halo,halo).intersected(bounds).toAlignedRect();
        if(crop.isEmpty())return false;
        const qreal scale=qMin(0.25,qMin(192.0/crop.width(),128.0/crop.height()));
        const QSize size(qMax(1,qCeil(crop.width()*scale)),qMax(1,qCeil(crop.height()*scale)));
        if(image.size()!=size){image=QImage(size,QImage::Format_ARGB32_Premultiplied);scratch=QImage(size,QImage::Format_ARGB32_Premultiplied);raw=QImage(size,QImage::Format_ARGB32_Premultiplied);raw.fill(Qt::transparent);sampled=false;blurred=false;}
        if(image.isNull()||scratch.isNull()||raw.isNull())return false;
        scratch.fill(Qt::transparent);
        {QPainter low(&scratch);low.scale(qreal(size.width())/crop.width(),qreal(size.height())/crop.height());low.translate(-crop.x(),-crop.y());low.drawPixmap(offset,sourcePixmap);}
        // QWidget paint changes do not always deliver SourceInvalidated.
        // Compare the bounded crop exactly; never display old UI pixels and
        // never rerun convolution just because the video underneath moved.
        if(sampled&&scratch==raw){return true;}
        bool opaque=false;for(int y=0;y<scratch.height()&&!opaque;++y){const auto *row=reinterpret_cast<const QRgb*>(scratch.constScanLine(y));for(int x=0;x<scratch.width();++x)if(qAlpha(row[x])){opaque=true;break;}}
        if(!opaque){sampled=false;return false;}
        raw.swap(scratch);++builds_;sampled=true;blurred=false;return true;
    }
protected:
    void draw(QPainter* painter)override{
        const auto bounds=sourceBoundingRect(Qt::LogicalCoordinates);
        if(mask.isEmpty()||bounds.isEmpty()){drawSource(painter);return;}
        // A QWidget drawSource can reset the destination painter clip. Qt's
        // cached original source pixmap preserves it when drawn as an image.
        // This is only the lower UI widget, never a video/canvas capture.
        QPoint offset;const auto original=sourcePixmap(Qt::LogicalCoordinates,&offset,NoPad);
        if(original.isNull()){if(composite)composite({},{});drawSource(painter);return;}
        rebuild(bounds,original,offset);
        if(!sampled){if(composite)composite({},{});drawSource(painter);return;}
        const bool composed=composite&&composite(crop,raw);
        if(!composed&&!blurred){pass(raw,scratch,true);pass(scratch,image,false);blurred=true;}
        QPainterPath source;source.addRect(bounds);
        painter->save();painter->setClipPath(source.subtracted(mask),Qt::IntersectClip);painter->drawPixmap(offset,original);painter->restore();
        painter->save();painter->setClipPath(mask,Qt::IntersectClip);painter->setRenderHint(QPainter::SmoothPixmapTransform,true);
        if(!composed)painter->drawImage(QRectF(crop),image);painter->restore();
    }
public:
    explicit OverlapBlur(QObject* parent=nullptr):QGraphicsEffect(parent){setEnabled(false);}
    void setComposite(std::function<bool(QRect,const QImage&)> fn){composite=std::move(fn);}
    void setOverlap(const QPainterPath& path,int padding=12){
        if(path==mask&&padding==halo)return;
        halo=padding;
        mask=path;sampled=false;blurred=false;
        if(path.isEmpty()){setEnabled(false);image=QImage();scratch=QImage();raw=QImage();crop=QRect();}
        else{if(!isEnabled())setEnabled(true);update();}
    }
    unsigned builds()const{return builds_;}
    QSize sampleSize()const{return image.size();}
};
