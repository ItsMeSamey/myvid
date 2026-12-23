#pragma once
#include <QtWidgets>
#include <QPainterPath>
#include <algorithm>
#include <cmath>

// Only normal UI widgets receive this effect. The video stays on its
// native GPU presentation path. Replace sharp lower UI pixels within the
// overlapping higher layer with one tiny, premultiplied, cached crop.
class OverlapBlur final : public QGraphicsEffect {
    QPainterPath mask;
    QRect crop;
    QImage image, scratch, raw;
    bool sampled=false;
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
    bool rebuild(const QRectF& bounds){
        crop=mask.boundingRect().adjusted(-12,-12,12,12).intersected(bounds).toAlignedRect();
        if(crop.isEmpty())return false;
        const qreal scale=qMin(0.25,qMin(192.0/crop.width(),128.0/crop.height()));
        const QSize size(qMax(1,qCeil(crop.width()*scale)),qMax(1,qCeil(crop.height()*scale)));
        if(image.size()!=size){image=QImage(size,QImage::Format_ARGB32_Premultiplied);scratch=QImage(size,QImage::Format_ARGB32_Premultiplied);raw=QImage(size,QImage::Format_ARGB32_Premultiplied);raw.fill(Qt::transparent);sampled=false;}
        if(image.isNull()||scratch.isNull()||raw.isNull())return false;
        scratch.fill(Qt::transparent);
        {QPainter low(&scratch);low.scale(qreal(size.width())/crop.width(),qreal(size.height())/crop.height());low.translate(-crop.x(),-crop.y());drawSource(&low);}
        // QWidget paint changes do not always deliver SourceInvalidated.
        // Compare the bounded crop exactly; never display old UI pixels and
        // never rerun convolution just because the video underneath moved.
        if(sampled&&scratch==raw){return true;}
        bool opaque=false;for(int y=0;y<scratch.height()&&!opaque;++y){const auto *row=reinterpret_cast<const QRgb*>(scratch.constScanLine(y));for(int x=0;x<scratch.width();++x)if(qAlpha(row[x])){opaque=true;break;}}
        if(!opaque){sampled=false;return false;}
        raw.swap(scratch);pass(raw,scratch,true);pass(scratch,image,false);++builds_;sampled=true;return true;
    }
protected:
    void draw(QPainter* painter)override{
        const auto bounds=sourceBoundingRect(Qt::LogicalCoordinates);
        if(mask.isEmpty()||bounds.isEmpty()){drawSource(painter);return;}
        rebuild(bounds);
        if(!sampled){drawSource(painter);return;}
        QPainterPath source;source.addRect(bounds);
        painter->save();painter->setClipPath(source.subtracted(mask),Qt::IntersectClip);drawSource(painter);painter->restore();
        painter->save();painter->setClipPath(mask,Qt::IntersectClip);painter->setRenderHint(QPainter::SmoothPixmapTransform,true);
        painter->drawImage(QRectF(crop),image);painter->restore();
    }
public:
    explicit OverlapBlur(QObject* parent=nullptr):QGraphicsEffect(parent){setEnabled(false);}
    void setOverlap(const QPainterPath& path){
        if(path==mask)return;
        mask=path;sampled=false;
        if(path.isEmpty()){setEnabled(false);image=QImage();scratch=QImage();raw=QImage();crop=QRect();}
        else{if(!isEnabled())setEnabled(true);update();}
    }
    unsigned builds()const{return builds_;}
    QSize sampleSize()const{return image.size();}
};
