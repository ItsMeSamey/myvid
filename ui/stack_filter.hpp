#pragma once
#include <QRect>
#include <QVector2D>
#include <QVector4D>
#include <array>
#include <algorithm>
#include <cmath>

// Dense separable Gaussian on adjacent texels. Pair adjacent weights
// exactly with hardware bilinear filtering (the center is a texel center).
// No widely spaced samples of sharp UI glyphs.
struct StackKernel {
    std::array<QVector2D,13> pairs{};
    int count=1;
};
inline StackKernel stackKernel(double sigma) {
    StackKernel k;
    sigma=std::max(.65,sigma);
    const int radius=std::clamp(int(std::ceil(3*sigma)),1,24);
    const auto weight=[sigma](int i){return std::exp(-.5*i*i/(sigma*sigma));};
    double total=1;
    for(int i=1;i<=radius;++i)total+=2*weight(i);
    k.pairs[0]=QVector2D(0,float(1/total));
    for(int i=1;i<=radius;i+=2){
        const double a=weight(i),b=i<radius?weight(i+1):0;
        k.pairs[k.count++]=QVector2D(float(i+b/(a+b)),float((a+b)/total));
    }
    return k;
}
inline QVector4D atlasRect(QRect tile,QSize atlas) {
    return QVector4D(float(tile.x())/atlas.width(),float(tile.y())/atlas.height(),
                     float(tile.width())/atlas.width(),float(tile.height())/atlas.height());
}
// Qt target/padded bounds top-down, atlas rows bottom-up. Map the target
// subrect into its padded tile without discarding the Gaussian halo.
inline QVector4D stackTargetAtlas(QRect target,QRect padded,QRect tile,QSize atlas) {
    const double sx=double(tile.width())/padded.width(),sy=double(tile.height())/padded.height();
    return QVector4D(float((tile.x()+(target.x()-padded.x())*sx)/atlas.width()),
                     float((tile.y()+(padded.y()+padded.height()-target.y()-target.height())*sy)/atlas.height()),
                     float(target.width()*sx/atlas.width()),float(target.height()*sy/atlas.height()));
}
