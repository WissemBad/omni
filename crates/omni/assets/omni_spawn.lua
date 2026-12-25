-- Written by omni. Spawns the model chosen in omni (garrysmod/data/omni_spawn.txt: "<kind><TAB><model path>").
if not SERVER then return end

local function chosen()
    local raw = file.Read("omni_spawn.txt", "DATA")
    if not raw or raw == "" then return end
    local kind, mdl = string.match(raw, "^(%w+)\t(.+)$")
    if not mdl then return end
    return kind, string.Trim(mdl)
end

local function spawn(ply)
    if not IsValid(ply) then return end
    local kind, mdl = chosen()
    if not mdl then return end
    if not util.IsValidModel(mdl) then
        ply:ChatPrint("omni: model not found: " .. mdl)
        return
    end
    util.PrecacheModel(mdl)
    if kind == "player" then
        ply:SetModel(mdl)
        ply:ChatPrint("omni: playermodel " .. mdl)
        return
    end
    local ent = ents.Create("prop_physics")
    if not IsValid(ent) then return end
    ent:SetModel(mdl)
    ent:SetPos(ply:EyePos() + ply:GetAimVector() * 110)
    ent:Spawn()
    ent:Activate()
    ply:ChatPrint("omni: " .. mdl)
end

hook.Add("PlayerInitialSpawn", "omni_spawn", function(ply)
    timer.Simple(3, function() spawn(ply) end)
end)
concommand.Add("omni_spawn", function(ply) spawn(ply) end)
