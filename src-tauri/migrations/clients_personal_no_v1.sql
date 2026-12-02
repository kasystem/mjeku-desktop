-- Mjeku 0.6.21 (2026-12-03): optional personal number of the patient.
-- Additive and nullable: older Mjeku versions never send the column and keep working.
-- Until this runs, 0.6.21 resends clients without personal_no (the number then stays on the device).
alter table mjeku.clients add column if not exists personal_no text;
notify pgrst, 'reload schema';
