-- HappyView signed with games.gamesgamesgamesgames.attestation when no
-- signature type was configured. The default is now
-- dev.happyview.attestationSignature. A stored setting still holding the old
-- default moves to the new one; signatures made under the old name still
-- verify. A type an operator chose is left alone.
UPDATE happyview_instance_settings
SET value = 'dev.happyview.attestationSignature'
WHERE key = 'attestation_sig_type'
  AND value = 'games.gamesgamesgamesgames.attestation';
