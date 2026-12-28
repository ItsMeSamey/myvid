#pragma once
#include <cstdint>

namespace presentation_receipt {
// A decoded/uploaded image is not a presentation. Keep at most one
// exact texture upload receipt until its successful draw is composed.
// One failed draw can reuse that texture, without asking the decoder for
// another frame. A newer upload, seek or visibility retirement wins.
enum class Drawn { None, First, Again };
class Gate {
    std::uint64_t upload=0,epoch=0;
    bool painted=false,retried=false;
    constexpr bool owns(std::uint64_t u,std::uint64_t e)const{
        return upload!=0&&epoch!=0&&u==upload&&e==epoch;
    }
public:
    constexpr void reset(){upload=epoch=0;painted=retried=false;}
    constexpr void candidate(std::uint64_t u,std::uint64_t e){
        reset();if(u&&e){upload=u;epoch=e;}
    }
    constexpr bool failed(std::uint64_t u,std::uint64_t e,bool current){
        if(!owns(u,e))return false;
        if(!current||retried){reset();return false;}
        retried=true;return true;
    }
    constexpr Drawn drawn(std::uint64_t u,std::uint64_t e,bool current){
        if(!owns(u,e))return Drawn::None;
        if(!current){reset();return Drawn::None;}
        if(painted)return Drawn::Again;
        painted=true;return Drawn::First;
    }
    constexpr void composed(std::uint64_t u,std::uint64_t e){
        if(owns(u,e))reset();
    }
};
}
